// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `pidash issue …` subcommands.
//!
//! Thin wrappers around the `/api/v1/` REST surface. JSON on stdout, JSON on
//! stderr for errors, exit codes per `api_client::EXIT_*`.

use std::io::Read;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value};

use crate::api_client::{
    ApiClient, CliEnv, CliError, EXIT_COMMITTED_INCOMPLETE, EXIT_INVALID, EXIT_NOT_FOUND,
    EXIT_SERVER, EXIT_UNKNOWN, report_error,
};
use crate::cli::runner_ops;

use super::member::{annotate_assignees, resolve_assignees};
use super::project;
use super::resolve::{
    ResolvedIssue, looks_like_uuid, resolve_issue, resolve_label_ref_groups, resolve_label_refs,
    resolve_state_name,
};

#[derive(Debug, Args)]
pub struct IssueArgs {
    #[command(subcommand)]
    pub command: IssueCommand,
}

#[derive(Debug, Subcommand)]
pub enum IssueCommand {
    /// Fetch a work item by `PROJ-123` identifier. Prints the full payload as
    /// JSON, including the blocker summary: `relations_summary` (`blocked_by`
    /// / `blocking` lists of `{identifier, state, state_group}`) and
    /// `has_open_blockers`, plus the attached code reviews: `code_reviews`
    /// (newest-first list of `{url, title, state, merged, draft, provider,
    /// external_iid}`, `[]` when the issue has no reviews).
    Get {
        /// Project-scoped identifier, e.g. `ENG-42`.
        identifier: String,
    },
    /// Check whether an agent run owns the issue's branch before you push to
    /// it. Reads the issue's `active_run` (the run occupying the issue's one
    /// run slot) and its working branch, and prints `{issue, busy,
    /// owned_by_caller, branch, active_run, advice}`. `busy` is true while
    /// another run is active on the issue: do not push to `branch` — comment
    /// on the issue instead. A run checking its own issue
    /// (`OPENDASH_RUN_ID` == `active_run.id`) gets `busy: false,
    /// owned_by_caller: true`. Read-only: it takes no lock. Exits 0 on a
    /// successful read (check `busy`); fails when the server does not report
    /// `active_run`, since ownership then cannot be verified.
    Busy {
        /// Project-scoped identifier, e.g. `ENG-42`.
        identifier: String,
    },
    /// Create a new work item under a project. If `--project` is omitted,
    /// the CLI uses OPENDASH_PROJECT_ID, local config default_project, or
    /// the workspace default project from Open Dash cloud. Prints the created
    /// work item as JSON: the server payload (`id`, `project`, `sequence_id`,
    /// `name`, `state`, …, and `url` when the deployment has a web base URL)
    /// plus `identifier` (`PROJ-123`). `--output id` prints only the
    /// identifier, for scripts.
    Create(CreateArgs),
    /// List work items in a project. Returns the server's paginated envelope
    /// (`{grouped_by, sub_grouped_by, total_count, next_cursor, prev_cursor,
    /// next_page_results, prev_page_results, count, total_pages,
    /// total_results, extra_stats, results: [...]}`). One invocation fetches
    /// one page — at most `per_page` items (server default and max: 1000) —
    /// so `count` alone cannot tell a complete list from a truncated one:
    /// when `next_page_results` is `true` the list is truncated at `count`
    /// of `total_count` items, and passing `next_cursor` back via `--cursor`
    /// fetches the next page. A note on stderr flags the truncation; stdout
    /// stays the bare envelope. Narrow the list with `--state`,
    /// `--state-group`, `--parent`, `--label`, `--priority`; `--fields`
    /// trims each item.
    List(ListArgs),
    /// Update fields on a work item. Pass only the fields you want to change.
    Patch(PatchArgs),
    /// Move a work item into another project in the same workspace.
    Move(MoveArgs),
    /// Full-text search across work item titles, descriptions, and
    /// comments. Returns matches with snippet, state, project, timestamps,
    /// and a relevance rank. Use it to recover historical context before
    /// starting similar work.
    Search(SearchArgs),
    /// Attach a GitHub pull request or GitLab merge request to a work item so
    /// Open Dash links it and tracks its status. Idempotent; one issue may have
    /// many code reviews, but one code review attaches to exactly one issue.
    AttachReview(AttachReviewArgs),
    /// Attach a GitHub pull request to a work item. Alias of `attach-review`
    /// kept for existing scripts.
    AttachPr(AttachReviewArgs),
    /// Re-grant a fresh ticking budget to an issue whose agent-ticker budget
    /// is exhausted, so the periodic agent runs resume. No-op (reports
    /// `granted: false`) unless the issue is currently in a ticking state
    /// (In Progress / In Review / In Test) AND its current budget is used up.
    ReTick {
        /// Project-scoped identifier, e.g. `ENG-42`.
        identifier: String,
    },
    /// Record that you have decided to wait on an open blocker, and buy back
    /// the tick this run is about to spend. Read your blockers, decide you
    /// cannot safely proceed, note why in the workpad, call this, and yield —
    /// the next cadence tick re-asks. Raises the issue's tick cap by 1, so
    /// the ending run costs no net budget. Bounded by one extra pool
    /// (`Project.agent_default_max_ticks`): past that it is a no-op reporting
    /// `wait_cap_reached`, and waiting then spends normal budget. A refusal
    /// is a normal exit 0 — check `applied` and `reason` in the printed JSON
    /// (`waited` | `wait_cap_reached` | `infinite_pool` | `no_ticker`). A
    /// transport or permission error exits non-zero like any other call;
    /// yield anyway rather than retrying in a loop.
    Wait {
        /// Project-scoped identifier, e.g. `ENG-42`.
        identifier: String,
    },
    /// Start an agent run on a work item, identical to clicking "Run AI" in
    /// the web app (same prompt, ticker reset, and runner pinning). Use it to
    /// kick an agent that has stalled or not picked up a reply. Prints the
    /// dispatched run as JSON. Exits non-zero when no run could be dispatched
    /// (a 409 whose body carries a machine-readable `reason`:
    /// `active_run_exists` | `no_pod` | `no_eligible_runner`, or one of the
    /// dedicated-runner refusals: `assigned_runner_offline` |
    /// `assigned_runner_paused` (with `pause_reason`) |
    /// `assigned_runner_not_owner`; the 409 body carries the `options`
    /// to offer next, including `pod_once`).
    RunAi(RunAiArgs),
    /// Record relations from a work item to others, e.g.
    /// `pidash issue relate ENG-7 --blocked-by ENG-3,ENG-4`. Pass exactly one
    /// relation flag; each takes a comma-separated list of identifiers (or
    /// UUIDs). Idempotent: pairs that already carry the relation come back
    /// under `unchanged`; pairs that already carry a *different* relation come
    /// back under `conflicts` and are left as is (`unrelate` first to change
    /// one). Prints `{issue, relation_type, created, unchanged, conflicts,
    /// relations}`.
    Relate(RelateArgs),
    /// Remove relations, e.g. `pidash issue unrelate ENG-7 --blocked-by ENG-3`.
    /// Only that exact relation is removed; pairs without it come back under
    /// `not_related` (not an error). Prints `{issue, relation_type, removed,
    /// not_related, relations}`.
    Unrelate(RelateArgs),
    /// Show a work item's children with a progress rollup — the answer to
    /// "how far along is this epic?" in one call. Prints `{issue, recursive,
    /// rollup, children, truncated}`: `rollup` is `{total, done, open,
    /// by_state_group}` where `done` counts completed AND cancelled children
    /// (both are closed); each child is `{id, identifier, name, state,
    /// state_group, priority, parent, depth, assignees: [{id,
    /// display_name}], active_run: {id, status} | null}`. `--recursive`
    /// walks every descendant (depth-first, `depth` 1 = direct child) and
    /// rolls them all up; `--open` lists only the children not yet closed
    /// while the rollup still counts them all. At most 1000 children are
    /// returned; `truncated` is true past that.
    Tree(TreeArgs),
    /// List a work item's relations grouped by type from its side
    /// (`blocked_by`, `blocking`, `relates_to`, …), each item `{id, identifier,
    /// name, state, state_group}`. Prints `{issue, relations}`.
    Relations {
        /// Project-scoped identifier, e.g. `ENG-42`.
        identifier: String,
    },
}

#[derive(Debug, Args)]
pub struct TreeArgs {
    /// Project-scoped identifier of the parent, e.g. `ENG-42`.
    pub identifier: String,

    /// Include every descendant, not just the direct children.
    #[arg(long)]
    pub recursive: bool,

    /// List only children whose state group is not `completed` or
    /// `cancelled`. The rollup still counts every child.
    #[arg(long)]
    pub open: bool,
}

/// Relation flags for `relate` / `unrelate`. Each names the relation from the
/// first issue's side: `relate A --blocked-by B` means "A is blocked by B" and
/// is the same edge as `relate B --blocking A`.
#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("relation")
        .required(true)
        .multiple(false)
        .args([
            "blocked_by", "blocking", "relates_to", "duplicate",
            "start_before", "start_after", "finish_before", "finish_after",
            "implemented_by", "implements",
        ]),
))]
pub struct RelateArgs {
    /// Project-scoped identifier, e.g. `ENG-42`.
    pub identifier: String,

    /// Issues this one cannot finish before (it waits on them).
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub blocked_by: Vec<String>,

    /// Issues waiting on this one.
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub blocking: Vec<String>,

    /// Loosely related issues (symmetric).
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub relates_to: Vec<String>,

    /// Duplicates of this issue (symmetric).
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub duplicate: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub start_before: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub start_after: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub finish_before: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub finish_after: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub implemented_by: Vec<String>,

    #[arg(long, value_delimiter = ',', num_args = 1..)]
    pub implements: Vec<String>,
}

impl RelateArgs {
    /// The one relation flag given, as `(relation_type, [issue refs])` with
    /// blank entries (`--blocked-by A,,B`) dropped.
    pub fn relation(&self) -> Result<(&'static str, Vec<String>), CliError> {
        let flags: [(&'static str, &Vec<String>); 10] = [
            ("blocked_by", &self.blocked_by),
            ("blocking", &self.blocking),
            ("relates_to", &self.relates_to),
            ("duplicate", &self.duplicate),
            ("start_before", &self.start_before),
            ("start_after", &self.start_after),
            ("finish_before", &self.finish_before),
            ("finish_after", &self.finish_after),
            ("implemented_by", &self.implemented_by),
            ("implements", &self.implements),
        ];
        let (relation_type, raw) =
            flags
                .into_iter()
                .find(|(_, v)| !v.is_empty())
                .ok_or_else(|| {
                    CliError::new(
                        EXIT_INVALID,
                        "pass one relation flag, e.g. --blocked-by ENG-3",
                    )
                })?;
        let refs: Vec<String> = raw
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .collect();
        if refs.is_empty() {
            return Err(CliError::new(
                EXIT_INVALID,
                format!(
                    "--{} needs at least one issue",
                    relation_type.replace('_', "-")
                ),
            ));
        }
        Ok((relation_type, refs))
    }
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Project identifier (slug like `ENG`) or project UUID.
    #[arg(long)]
    pub project: Option<String>,

    /// Title (required).
    #[arg(long)]
    pub title: String,

    #[command(flatten)]
    pub description: DescriptionArgs,

    /// Priority: `none|low|medium|high|urgent`.
    #[arg(long)]
    pub priority: Option<String>,

    /// Initial state — exact state name (case-insensitive) or a state UUID.
    #[arg(long)]
    pub state: Option<String>,

    /// Parent issue — project-scoped identifier (`PROJ-123`) or a raw UUID.
    /// Attaches the new work item as a sub-issue of the given parent.
    #[arg(long)]
    pub parent: Option<String>,

    /// Labels to attach — comma-separated names (case-insensitive) and/or
    /// UUIDs, e.g. `--label bug,frontend`. Every label must already exist in
    /// the project; list them with `opendash label list` and create missing
    /// ones with `opendash label create`.
    #[arg(long)]
    pub label: Option<String>,

    /// Dedicate the issue to one runner — name or UUID. Names resolve
    /// within the issue's project, among runners the caller can see; an
    /// ambiguous name is an error listing the matches. The runner's pod
    /// must agree with `--pod` (or the issue's pod); the server validates.
    #[arg(long)]
    pub runner: Option<String>,

    /// Pod the issue routes to — name or UUID. Names resolve within the
    /// issue's project (accept the full `<PROJ>_<name>` or the bare
    /// `<name>`); without `--runner` this clears any dedicated runner.
    #[arg(long)]
    pub pod: Option<String>,

    /// Assign a person — a UUID, display name, email or full name
    /// (case-insensitive). Repeatable for several assignees. Every value
    /// must be a member of the project (`opendash member list`); an unknown
    /// one is an error and nothing is created. Assigning a person never
    /// starts an agent run.
    #[arg(long = "assignee", value_name = "USER")]
    pub assignee: Vec<String>,

    /// What to print: `json` (default) — the created work item, including
    /// `identifier`, `sequence_id` and `url`; `id` — only the identifier
    /// (`PROJ-123`) and a newline, for scripts. If the item was created but
    /// its identifier cannot be determined, `id` exits 7 (the write is
    /// committed; do not retry), never 5 (server error).
    #[arg(long, value_enum, default_value_t = CreateOutput::Json)]
    pub output: CreateOutput,
}

/// Output shape of `pidash issue create`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CreateOutput {
    Json,
    Id,
}

/// The description source shared by `create` and `patch`: inline or from a
/// file (`-` = stdin). Both are markdown; the server converts it to the
/// editor's rich text, so headings, lists, task lists, code and tables keep
/// their structure.
#[derive(Debug, Default, Args)]
pub struct DescriptionArgs {
    /// Description as markdown. `--description ""` clears it.
    #[arg(long, conflicts_with = "description_file")]
    pub description: Option<String>,

    /// Read the markdown description from a file; `-` reads it from stdin.
    /// Prefer this for long or multi-line bodies. An empty file is an error.
    #[arg(long = "description-file", value_name = "PATH")]
    pub description_file: Option<PathBuf>,
}

#[derive(Debug, Default, Args)]
pub struct ListArgs {
    /// Project identifier (slug like `ENG`) or project UUID.
    #[arg(long)]
    pub project: String,

    /// Pagination cursor returned from a prior page (the `next_cursor` field).
    #[arg(long)]
    pub cursor: Option<String>,

    /// Items per page. The server default (1000) is also the maximum, so a
    /// project with more items can only be read by walking `--cursor` pages.
    #[arg(long)]
    pub per_page: Option<u32>,

    /// Order-by field, e.g. `-created_at` (default), `priority`, `state__name`.
    #[arg(long)]
    pub order_by: Option<String>,

    /// Only items in these states — comma-separated state names
    /// (case-insensitive) and/or UUIDs. The server rejects an unknown name
    /// and lists the valid ones.
    #[arg(long)]
    pub state: Option<String>,

    /// Only items in these state groups — comma-separated from `backlog`,
    /// `unstarted`, `started`, `review`, `test`, `completed`, `cancelled`,
    /// plus shortcuts `open` (`backlog,unstarted,started,review,test`),
    /// `closed` (`completed,cancelled`) and `all` (no filter). Aliases may be
    /// mixed with concrete groups, e.g. `open,completed`. Defaults to `open`
    /// when neither `--state` nor `--state-group` is given. If `--state` or
    /// `--state-group` is given, the default is disabled.
    #[arg(long)]
    pub state_group: Option<String>,

    /// Only sub-issues of this parent — `PROJ-123` identifier or UUID — or
    /// `none` for top-level items only.
    #[arg(long)]
    pub parent: Option<String>,

    /// Only items carrying any of these labels — comma-separated names
    /// (case-insensitive) and/or UUIDs.
    #[arg(long)]
    pub label: Option<String>,

    /// Only items with these priorities — comma-separated from
    /// `urgent`, `high`, `medium`, `low`, `none`.
    #[arg(long)]
    pub priority: Option<String>,

    /// Return only these fields per item, comma-separated, e.g.
    /// `id,sequence_id,name,state,state_detail,parent`. `state` is the state
    /// UUID; `state_detail` is `{name, group}` for it (null without a state).
    #[arg(long)]
    pub fields: Option<String>,
}

#[derive(Debug, Args)]
pub struct PatchArgs {
    /// Project-scoped identifier, e.g. `ENG-42`.
    pub identifier: String,

    /// Target state — either the exact state name (case-insensitive) or a state UUID.
    /// Agent runs start on a state *change*: naming the state the issue is
    /// already in is not expected to queue a run, and the output then carries
    /// an advisory `state_unchanged` object pointing at `pidash issue run-ai`.
    #[arg(long)]
    pub state: Option<String>,

    /// New title.
    #[arg(long)]
    pub title: Option<String>,

    #[command(flatten)]
    pub description: DescriptionArgs,

    /// Priority: `none|low|medium|high|urgent`.
    #[arg(long)]
    pub priority: Option<String>,

    /// New parent issue — project-scoped identifier (`PROJ-123`) or a raw
    /// UUID. Mutually exclusive with `--clear-parent`.
    #[arg(long, conflicts_with = "clear_parent")]
    pub parent: Option<String>,

    /// Detach the current parent, making this a top-level issue (sends
    /// `parent: null`). Mutually exclusive with `--parent`.
    #[arg(long)]
    pub clear_parent: bool,

    /// Replace the issue's labels with exactly these — comma-separated names
    /// (case-insensitive) and/or UUIDs. Labels not listed are detached. To
    /// change one label without restating the rest, use `--add-label` /
    /// `--remove-label`.
    #[arg(long, conflicts_with_all = ["add_label", "remove_label", "clear_labels"])]
    pub label: Option<String>,

    /// Attach these labels, keeping the ones already on the issue. Repeatable,
    /// and each use may be comma-separated. Attaching a label the issue
    /// already carries is a no-op, not an error.
    #[arg(long = "add-label", value_name = "LABELS")]
    pub add_label: Vec<String>,

    /// Detach these labels, keeping the rest. Repeatable, and each use may be
    /// comma-separated. Detaching a label the issue does not carry is a no-op.
    #[arg(long = "remove-label", value_name = "LABELS")]
    pub remove_label: Vec<String>,

    /// Detach every label (sends `labels: []`). Mutually exclusive with the
    /// other label flags.
    #[arg(long, conflicts_with_all = ["add_label", "remove_label"])]
    pub clear_labels: bool,

    /// Record the git branch this issue's work lives on, so later agent runs
    /// check it out instead of cutting a new one. Set it only after the
    /// branch exists on the remote. `--git-work-branch ""` clears it.
    #[arg(long = "git-work-branch", value_name = "BRANCH")]
    pub git_work_branch: Option<String>,

    /// Dedicate the issue to one runner — name or UUID. Names resolve
    /// within the issue's project, among runners the caller can see; an
    /// ambiguous name is an error listing the matches. Mutually exclusive
    /// with `--clear-runner`. An executor write never clears the runner.
    #[arg(long, conflicts_with = "clear_runner")]
    pub runner: Option<String>,

    /// Return the issue to "any runner in the pod" (sends
    /// `assigned_runner: null`). Mutually exclusive with `--runner`.
    #[arg(long)]
    pub clear_runner: bool,

    /// Pod the issue routes to — name or UUID. Names resolve within the
    /// issue's project (accept the full `<PROJ>_<name>` or the bare
    /// `<name>`). Without `--runner`, this also clears any dedicated
    /// runner; with `--runner` the two must agree (server-validated).
    #[arg(long)]
    pub pod: Option<String>,

    /// Work type for this issue (e.g. `software`, `general`) — selects which
    /// per-work-type guidance the agent prompts carry. The server validates
    /// the key and rejects agent-attributed changes while the issue is being
    /// worked. Mutually exclusive with `--clear-work-type`.
    #[arg(long = "work-type", conflicts_with = "clear_work_type")]
    pub work_type: Option<String>,

    /// Clear the per-issue work type, inheriting the project default (sends
    /// `work_type: null`). Mutually exclusive with `--work-type`.
    #[arg(long = "clear-work-type")]
    pub clear_work_type: bool,

    /// Replace the issue's assignees with exactly these people — each a
    /// UUID, display name, email or full name (case-insensitive).
    /// Repeatable. Every value must be a member of the project (`pidash
    /// member list`); an unknown one is an error and nothing is written.
    /// Assigning a person never starts an agent run. Mutually exclusive
    /// with `--clear-assignees`.
    #[arg(
        long = "assignee",
        value_name = "USER",
        conflicts_with = "clear_assignees"
    )]
    pub assignee: Vec<String>,

    /// Unassign everyone (sends `assignees: []`). Mutually exclusive with
    /// `--assignee`.
    #[arg(long = "clear-assignees")]
    pub clear_assignees: bool,
}

#[derive(Debug, Args)]
pub struct RunAiArgs {
    /// Project-scoped identifier, e.g. `ENG-42`.
    pub identifier: String,

    /// Run on any runner in the issue's pod for this run only, instead of
    /// the issue's dedicated runner (sends `pin: "pod_once"`). The issue
    /// stays dedicated; only this run is unpinned. Offered by the
    /// dedicated-runner refusal bodies (`assigned_runner_offline`,
    /// `assigned_runner_paused`, `assigned_runner_not_owner`).
    #[arg(long)]
    pub pod_once: bool,
}

#[derive(Debug, Args)]
pub struct MoveArgs {
    /// Project-scoped identifier, e.g. `ENG-42`.
    pub identifier: String,

    /// Target project identifier (slug like `ENG`) or project UUID.
    #[arg(long)]
    pub project: String,
}

#[derive(Debug, Args)]
pub struct AttachReviewArgs {
    /// Project-scoped identifier, e.g. `ENG-42`.
    pub identifier: String,

    /// GitHub pull request or GitLab merge request URL.
    #[arg(long)]
    pub url: String,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Search pattern. Supports websearch syntax: quoted phrases, `OR`,
    /// `-exclude`. Stem-aware (e.g. `color` finds `colors`, `colored`).
    pub query: String,

    /// Scope to a single project (slug like `ENG` or project UUID).
    /// Omit to search the whole workspace.
    #[arg(long)]
    pub project: Option<String>,

    /// Filter by status: `open` (open), `closed` (completed/cancelled) or
    /// `all` (default). Alias of `--state-group` for search.
    #[arg(long, default_value = "all")]
    pub status: String,

    /// Alias of `--status` for consistency with `issue list` — `open`,
    /// `closed` or `all`. When set, it takes precedence over `--status`.
    #[arg(long = "state-group", value_name = "GROUP")]
    pub state_group: Option<String>,

    /// Lower bound on `updated_at`, ISO 8601 (e.g. `2025-01-01T00:00:00Z`).
    #[arg(long)]
    pub since: Option<String>,

    /// Max results to return. Server default is 10, hard cap is 50 —
    /// tuned for agent context windows.
    #[arg(long)]
    pub limit: Option<u32>,

    /// Sort order: `rank` (relevance, default), `-created`
    /// (newest first), `-updated` (most-recently-updated first). The
    /// server rejects other values with a 400.
    #[arg(long)]
    pub sort: Option<String>,
}

pub async fn run(args: IssueArgs, paths: &crate::util::paths::Paths) -> i32 {
    let env = match CliEnv::resolve(paths) {
        Ok(e) => e,
        Err(e) => return report_error(&e),
    };
    let client = match ApiClient::new(env) {
        Ok(c) => c,
        Err(e) => return report_error(&CliError::new(EXIT_UNKNOWN, format!("{e}"))),
    };

    let result = match args.command {
        IssueCommand::Get { identifier } => cmd_get(&client, &identifier).await,
        IssueCommand::Busy { identifier } => cmd_busy(&client, &identifier).await,
        IssueCommand::Create(a) => cmd_create(&client, paths, a).await,
        IssueCommand::List(a) => cmd_list(&client, a).await,
        IssueCommand::Patch(p) => cmd_patch(&client, p).await,
        IssueCommand::Move(m) => cmd_move(&client, m).await,
        IssueCommand::Search(s) => cmd_search(&client, s).await,
        IssueCommand::AttachReview(a) => cmd_attach_review(&client, a).await,
        IssueCommand::AttachPr(a) => cmd_attach_review(&client, a).await,
        IssueCommand::ReTick { identifier } => cmd_re_tick(&client, &identifier).await,
        IssueCommand::Wait { identifier } => cmd_wait(&client, &identifier).await,
        IssueCommand::RunAi(a) => cmd_run_ai(&client, &a.identifier, a.pod_once).await,
        IssueCommand::Relate(a) => cmd_relate(&client, a, RelationOp::Relate).await,
        IssueCommand::Unrelate(a) => cmd_relate(&client, a, RelationOp::Unrelate).await,
        IssueCommand::Relations { identifier } => cmd_relations(&client, &identifier).await,
        IssueCommand::Tree(a) => cmd_tree(&client, a).await,
    };
    match result {
        Ok(()) => 0,
        Err(e) => report_error(&e),
    }
}

async fn cmd_get(client: &ApiClient, identifier: &str) -> Result<(), CliError> {
    let issue = get_issue(client, identifier).await?;
    println!(
        "{}",
        serde_json::to_string(&issue).expect("serialize JSON value")
    );
    Ok(())
}

/// The JSON document `pidash issue get` prints. The server payload is passed
/// through verbatim, so its blocker summary (`relations_summary`,
/// `has_open_blockers`) and its attached code reviews (`code_reviews`)
/// reach the agent exactly as the API and the run prompt describe them.
/// Nothing is synthesized: an older server that doesn't send a block
/// yields a payload without it.
pub async fn get_issue(client: &ApiClient, identifier: &str) -> Result<Value, CliError> {
    Ok(resolve_issue(client, identifier).await?.raw)
}

async fn cmd_busy(client: &ApiClient, identifier: &str) -> Result<(), CliError> {
    let report = issue_busy(client, identifier).await?;
    println!(
        "{}",
        serde_json::to_string(&report).expect("serialize JSON value")
    );
    Ok(())
}

/// One by-identifier GET, then [`busy_report`] against the caller's own
/// run id (`OPENDASH_RUN_ID`).
///
/// A server that reports run ownership always sends the `active_run` key on
/// a single-issue read (`null` when idle). When the key is missing the server
/// predates it, and an active run would be invisible: fail rather than call
/// the branch free. Any value other than `null` or an object is malformed and
/// fails the same way.
pub async fn issue_busy(client: &ApiClient, identifier: &str) -> Result<Value, CliError> {
    let issue = resolve_issue(client, identifier).await?;
    match issue.raw.get("active_run") {
        None => {
            return Err(CliError::new(
                EXIT_SERVER,
                format!(
                    "cannot verify who owns the branch of {identifier}: the server's issue read has \
                     no active_run field (the server predates it), so an active run would not show. \
                     Do not push on this result; comment on the issue instead"
                ),
            ));
        }
        // Only `null` (idle) or an object (a run holds the slot) is an answer.
        Some(Value::Null | Value::Object(_)) => {}
        Some(other) => {
            return Err(CliError::new(
                EXIT_SERVER,
                format!(
                    "cannot verify who owns the branch of {identifier}: the server sent a malformed \
                     active_run ({other}) instead of null or a run. Do not push on this result; \
                     comment on the issue instead"
                ),
            ));
        }
    }
    Ok(busy_report(
        &issue.raw,
        identifier,
        client.env.run_id.as_deref(),
    ))
}

/// The `pidash issue busy` document, built from the issue-detail payload.
///
/// `active_run` is the server's block verbatim (`null` when no run occupies
/// the slot).
/// `branch` is the run's `active_run.branch` when the block has that key
/// (an explicit `null` stays `null`); only a block without the key falls
/// back to the issue's `git_work_branch`. With no active run it is the
/// issue's `git_work_branch`.
/// Any active run other than the caller's own makes the branch busy, from
/// `queued` on: a queued run is about to check that branch out.
pub fn busy_report(raw: &Value, identifier: &str, caller_run_id: Option<&str>) -> Value {
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let active_run = raw
        .get("active_run")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(Value::Null);
    let run_id = non_empty(active_run.get("id"));
    // An explicit `branch` (even `null`) is the server's answer for the run;
    // the top-level `git_work_branch` is only a fallback for servers whose
    // block has no `branch` key.
    let branch = match active_run.get("branch") {
        Some(b) => non_empty(Some(b)),
        None => non_empty(raw.get("git_work_branch")),
    };
    let owned_by_caller = match (run_id.as_deref(), caller_run_id) {
        (Some(run), Some(caller)) => run.eq_ignore_ascii_case(caller.trim()),
        _ => false,
    };
    // Fail closed: any non-null block means a run holds the slot, even when
    // its id is missing.
    let busy = active_run.is_object() && !owned_by_caller;
    let advice = if owned_by_caller {
        "this run owns the issue; push to its branch as usual".to_string()
    } else if busy {
        let status = non_empty(active_run.get("status")).unwrap_or_else(|| "active".to_string());
        let run = run_id.as_deref().unwrap_or("(id unknown)");
        match branch.as_deref() {
            Some(b) => format!(
                "agent run {run} ({status}) owns branch {b}: do not push to it; comment on {identifier} instead"
            ),
            None => format!(
                "agent run {run} ({status}) is working on {identifier}: do not push to its branch; comment on the issue instead"
            ),
        }
    } else {
        "no agent run is active on this issue; the branch is free".to_string()
    };
    serde_json::json!({
        "issue": identifier,
        "busy": busy,
        "owned_by_caller": owned_by_caller,
        "branch": branch,
        "active_run": active_run,
        "advice": advice,
    })
}

pub async fn cmd_create(
    client: &ApiClient,
    paths: &crate::util::paths::Paths,
    args: CreateArgs,
) -> Result<(), CliError> {
    if args.title.trim().is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--title must not be empty"));
    }

    // Read the body before any network call so a bad path or empty stdin
    // fails fast without resolving the project.
    let description = load_description(&args.description, std::io::stdin())?;
    let project_ref = resolve_project_ref(client, paths, args.project.as_deref()).await?;

    // Resolve the network-dependent fields first, then hand the already-resolved
    // values to the pure body builder so the URL/body contract is unit-testable.
    let state_uuid = match args.state.as_deref() {
        Some(state) if looks_like_uuid(state) => Some(state.to_string()),
        Some(state) => Some(resolve_state_name(client, &project_ref, state).await?),
        None => None,
    };
    let parent_uuid = match args.parent.as_deref() {
        Some(parent) => Some(resolve_parent_id(client, parent).await?),
        None => None,
    };
    let label_uuids = match args.label.as_deref() {
        Some(labels) => Some(resolve_label_refs(client, &project_ref, labels).await?),
        None => None,
    };
    let assigned_runner = match args.runner.as_deref() {
        Some(runner) => Some(resolve_runner_ref(client, &project_ref, runner).await?),
        None => None,
    };
    let assigned_pod = match args.pod.as_deref() {
        Some(pod) => Some(resolve_pod_ref(client, &project_ref, pod).await?),
        None => None,
    };
    let assignee_ids = if args.assignee.is_empty() {
        None
    } else {
        Some(resolve_assignees(client, &project_ref, &args.assignee).await?)
    };

    let body = build_create_body(
        args.title,
        description.as_deref(),
        args.priority,
        state_uuid,
        parent_uuid,
        label_uuids,
        assigned_pod,
        assigned_runner,
        assignee_ids.clone(),
    );

    let path = format!(
        "workspaces/{}/projects/{}/work-items/",
        client.env.workspace_slug, project_ref
    );
    // The POST alone gates creation (an unknown project is its 404), so
    // create needs no permission beyond the one the server checks for it.
    let resp = client.post(&path, &Value::Object(body)).await?;
    let created = add_identifier(client, resp).await;
    let created = annotate_assignees(created, assignee_ids.as_deref());
    match args.output {
        CreateOutput::Json => println!(
            "{}",
            serde_json::to_string(&created).expect("serialize JSON value")
        ),
        CreateOutput::Id => {
            let identifier = created
                .get("identifier")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    let id = created.get("id").and_then(Value::as_str).unwrap_or("?");
                    // The POST succeeded, so the write is committed: exit with
                    // the committed-write code, not EXIT_SERVER (which a 5xx
                    // also maps to), so retry logic can stop safely.
                    CliError::new(
                        EXIT_COMMITTED_INCOMPLETE,
                        format!(
                            "work item {id} was created, but its identifier could not be \
                             determined from the response; do not retry the create"
                        ),
                    )
                })?;
            println!("{identifier}");
        }
    }
    Ok(())
}

/// Add the `PROJ-123` `identifier` to a created work item's payload. The key
/// is taken, in order, from a server-sent `identifier`, from the item's own
/// `url` (`.../browse/PROJ-123`), or, when the deployment sends no `url`,
/// from a read of the item's project after the POST. Taking it from the
/// created item keeps it in step with the `url` even if the project's
/// identifier changes around the write. If none of these is available the
/// payload is returned without an `identifier` and a note goes to stderr:
/// the item exists, so this is not a failure of the create.
async fn add_identifier(client: &ApiClient, created: Value) -> Value {
    if created.get("identifier").is_some() {
        return created;
    }
    let Some(seq) = created.get("sequence_id").and_then(Value::as_u64) else {
        return created;
    };
    if let Some(prefix) = created
        .get("url")
        .and_then(Value::as_str)
        .and_then(|url| project_identifier_from_url(url, seq))
    {
        let prefix = prefix.to_string();
        return with_identifier(created, &prefix);
    }
    let project_ref = created
        .get("project")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(project_ref) = project_ref {
        match project::get_project(client, &project_ref).await {
            Ok(project) => return with_identifier(created, &project.identifier),
            Err(e) => eprintln!(
                "note: the work item was created, but its identifier could not be \
                 built: reading project {project_ref} failed: {}",
                e.message
            ),
        }
    }
    created
}

/// The `PROJ` in a created item's browse `url` (`.../browse/PROJ-123`),
/// provided the key there ends in the item's own `sequence_id`.
fn project_identifier_from_url(url: &str, sequence_id: u64) -> Option<&str> {
    let key = url.trim_end_matches('/').rsplit_once("/browse/")?.1;
    let (prefix, seq) = key.rsplit_once('-')?;
    (!prefix.is_empty() && !prefix.contains('/') && seq == sequence_id.to_string())
        .then_some(prefix)
}

/// Add `identifier` = `<project_identifier>-<sequence_id>` to a created work
/// item's payload. A payload that already has an `identifier`, or has no
/// `sequence_id`, is returned unchanged.
fn with_identifier(mut created: Value, project_identifier: &str) -> Value {
    if let Some(obj) = created.as_object_mut()
        && !obj.contains_key("identifier")
        && let Some(seq) = obj.get("sequence_id").and_then(Value::as_u64)
    {
        obj.insert(
            "identifier".into(),
            Value::String(format!("{project_identifier}-{seq}")),
        );
    }
    created
}

/// Assemble the `work-items` POST body from already-resolved values. Kept pure
/// (no network) so the field contract — including the `description_markdown`
/// key and the `parent` FK the MCP path also sends — is unit-testable.
#[allow(clippy::too_many_arguments)]
fn build_create_body(
    title: String,
    description: Option<&str>,
    priority: Option<String>,
    state_uuid: Option<String>,
    parent_uuid: Option<String>,
    label_uuids: Option<Vec<String>>,
    assigned_pod: Option<String>,
    assigned_runner: Option<String>,
    assignee_ids: Option<Vec<String>>,
) -> Map<String, Value> {
    let mut body: Map<String, Value> = Map::new();
    body.insert("name".into(), Value::String(title));
    if let Some(desc) = description {
        // Send the raw markdown; the server converts it with the same
        // markdown -> Tiptap HTML converter pages use and stores the result in
        // `description_html`, so there is one converter for CLI and MCP.
        body.insert(
            "description_markdown".into(),
            Value::String(desc.to_string()),
        );
    }
    if let Some(prio) = priority {
        body.insert("priority".into(), Value::String(prio));
    }
    if let Some(uuid) = state_uuid {
        body.insert("state".into(), Value::String(uuid));
    }
    if let Some(uuid) = parent_uuid {
        body.insert("parent".into(), Value::String(uuid));
    }
    if let Some(uuids) = label_uuids {
        body.insert("labels".into(), label_array(uuids));
    }
    if let Some(pod) = assigned_pod {
        // v1 field name for the pod assignment.
        body.insert("assigned_pod".into(), Value::String(pod));
    }
    if let Some(runner) = assigned_runner {
        // v1 field name for the dedicated runner.
        body.insert("assigned_runner".into(), Value::String(runner));
    }
    if let Some(ids) = assignee_ids {
        body.insert("assignees".into(), string_array(ids));
    }
    body
}

/// The `labels` field both write paths send: a JSON array of label UUIDs. The
/// server replaces the issue's whole label set with it, so an empty array
/// detaches every label.
fn label_array(uuids: Vec<String>) -> Value {
    string_array(uuids)
}

/// A JSON array of strings. `assignees` uses it like `labels`: the server
/// replaces the issue's whole assignee set, so `[]` unassigns everyone.
fn string_array(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

/// Resolve a `--parent` value to an issue UUID. A raw UUID is accepted as-is
/// (mirroring `--state`); otherwise the `PROJ-123` identifier is resolved via
/// the by-identifier GET. Empty input is a clean pre-API error; a well-formed
/// but nonexistent identifier surfaces as the GET's not-found error, and the
/// server owns cross-workspace/cross-project validation of the final `parent`.
async fn resolve_parent_id(client: &ApiClient, parent: &str) -> Result<String, CliError> {
    let trimmed = parent.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--parent must not be empty"));
    }
    if looks_like_uuid(trimmed) {
        Ok(trimmed.to_string())
    } else {
        Ok(resolve_issue(client, trimmed).await?.id)
    }
}

/// One runner of a project, as the v1 runners list returns it.
#[derive(Debug, Clone)]
pub struct ProjectRunner {
    pub id: String,
    pub name: String,
}

/// One pod of a project, as `/api/v1/runner/projects/` embeds it.
#[derive(Debug, Clone)]
pub struct ProjectPod {
    pub id: String,
    pub name: String,
}

/// Fetch every runner of a project through the token-accessible v1 list
/// (`GET workspaces/<slug>/runners/?project=<id>`), accepting a bare list
/// or the paginated envelope like the states/labels fetchers do.
pub async fn fetch_project_runners(
    client: &ApiClient,
    project_id: &str,
) -> Result<Vec<ProjectRunner>, CliError> {
    let path = format!(
        "workspaces/{}/runners/?project={}",
        client.env.workspace_slug,
        percent_encode_value(project_id)
    );
    let body = client.get(&path).await?;
    let rows = body
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
        .ok_or_else(|| CliError::new(EXIT_SERVER, "runners response is not a list"))?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(ProjectRunner {
                id: r.get("id")?.as_str()?.to_string(),
                name: r.get("name")?.as_str()?.to_string(),
            })
        })
        .collect())
}

/// Fetch every pod of a project through `/api/v1/runner/projects/`, which
/// embeds `pods: [{id, name, is_default}]` on each project row.
pub async fn fetch_project_pods(
    client: &ApiClient,
    project_id: &str,
) -> Result<Vec<ProjectPod>, CliError> {
    let path = "runner/projects/".to_string();
    let body = client.get(&path).await?;
    let rows = body
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
        .ok_or_else(|| CliError::new(EXIT_SERVER, "projects response is not a list"))?;
    let project = rows
        .iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(project_id))
        .ok_or_else(|| CliError::new(EXIT_NOT_FOUND, "project not found"))?;
    let pods = project
        .get("pods")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(pods
        .iter()
        .filter_map(|p| {
            Some(ProjectPod {
                id: p.get("id")?.as_str()?.to_string(),
                name: p.get("name")?.as_str()?.to_string(),
            })
        })
        .collect())
}

/// Match a runner name (case-insensitive, trimmed) against a project's
/// runners and return the UUID. Pure so the resolution rules — including
/// the ambiguity error listing the matches — are unit-testable.
pub fn match_runner(rows: &[ProjectRunner], needle: &str) -> Result<String, CliError> {
    let needle = needle.trim().to_lowercase();
    let matches: Vec<&ProjectRunner> = rows
        .iter()
        .filter(|r| r.name.trim().to_lowercase() == needle)
        .collect();
    match matches.len() {
        1 => Ok(matches[0].id.clone()),
        0 => {
            let available: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
            Err(
                CliError::new(EXIT_NOT_FOUND, format!("runner '{needle}' not found"))
                    .with_detail(format!("available: {}", available.join(", "))),
            )
        }
        n => {
            let listed: Vec<String> = matches
                .iter()
                .map(|r| format!("{} ({})", r.name, r.id))
                .collect();
            Err(CliError::new(
                EXIT_INVALID,
                format!("runner name '{needle}' matched {n} runners; disambiguate with the UUID"),
            )
            .with_detail(format!("matches: {}", listed.join(", "))))
        }
    }
}

/// Match a pod name against a project's pods. Accepts the full
/// `<PROJ>_<name>` or the bare `<name>` (the suffix after the project
/// prefix). Pure so the resolution rules are unit-testable.
pub fn match_pod(rows: &[ProjectPod], needle: &str) -> Result<String, CliError> {
    let needle = needle.trim();
    let full: Vec<&ProjectPod> = rows.iter().filter(|p| p.name == needle).collect();
    let candidates: Vec<&ProjectPod> = if full.is_empty() {
        rows.iter()
            .filter(|p| {
                let bare = p
                    .name
                    .split_once('_')
                    .map(|(_, suffix)| suffix)
                    .unwrap_or(&p.name);
                bare == needle
            })
            .collect()
    } else {
        full
    };
    match candidates.len() {
        1 => Ok(candidates[0].id.clone()),
        0 => {
            let available: Vec<String> = rows.iter().map(|p| p.name.clone()).collect();
            Err(
                CliError::new(EXIT_NOT_FOUND, format!("pod '{needle}' not found"))
                    .with_detail(format!("available: {}", available.join(", "))),
            )
        }
        n => {
            let listed: Vec<String> = candidates
                .iter()
                .map(|p| format!("{} ({})", p.name, p.id))
                .collect();
            Err(CliError::new(
                EXIT_INVALID,
                format!("pod name '{needle}' matched {n} pods; disambiguate with the UUID"),
            )
            .with_detail(format!("matches: {}", listed.join(", "))))
        }
    }
}

/// Resolve a `--runner` value to a runner UUID. A raw UUID is accepted
/// as-is (mirroring `--state`); otherwise the name is resolved within the
/// project through the v1 runners list.
pub async fn resolve_runner_ref(
    client: &ApiClient,
    project_id: &str,
    value: &str,
) -> Result<String, CliError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--runner must not be empty"));
    }
    if looks_like_uuid(trimmed) {
        return Ok(trimmed.to_string());
    }
    let rows = fetch_project_runners(client, project_id).await?;
    match_runner(&rows, trimmed)
}

/// Resolve a `--pod` value to a pod UUID. A raw UUID is accepted as-is;
/// otherwise the name is resolved within the project through
/// `/api/v1/runner/projects/`.
pub async fn resolve_pod_ref(
    client: &ApiClient,
    project_id: &str,
    value: &str,
) -> Result<String, CliError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--pod must not be empty"));
    }
    if looks_like_uuid(trimmed) {
        return Ok(trimmed.to_string());
    }
    let rows = fetch_project_pods(client, project_id).await?;
    match_pod(&rows, trimmed)
}

/// The token-accessible v1 runners list path with the project filter.
pub fn runners_list_path(
    workspace_slug: &str,
    project_id: &str,
    assignable_for: Option<&str>,
) -> String {
    let mut params = vec![("project".to_string(), project_id.to_string())];
    if let Some(value) = assignable_for {
        params.push(("assignable_for".to_string(), value.to_string()));
    }
    let query = build_query_string(
        &params
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect::<Vec<_>>(),
    );
    format!("workspaces/{workspace_slug}/runners/{query}")
}

/// Resolve the project a command operates on: the explicit `--project`, else
/// `OPENDASH_PROJECT_ID`, else the local config default, else the workspace
/// default project. `pub(super)` so the sibling `label` subcommands default
/// `--project` the same way rather than re-implementing the chain.
pub(crate) async fn resolve_project_ref(
    client: &ApiClient,
    paths: &crate::util::paths::Paths,
    explicit: Option<&str>,
) -> Result<String, CliError> {
    if let Some(project) = explicit.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(project.to_string());
    }
    if let Ok(project) = std::env::var("OPENDASH_PROJECT_ID") {
        let trimmed = project.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(project) = runner_ops::load_cli_default_project(paths)
        .map_err(|e| CliError::new(EXIT_UNKNOWN, format!("loading default project: {e}")))?
        && !project.trim().is_empty()
    {
        return Ok(project);
    }
    if let Some(default_project) = project::default_project(client).await? {
        return Ok(default_project.identifier);
    }
    Err(CliError::new(
        EXIT_INVALID,
        "--project is required because no default project is configured",
    ))
}

async fn cmd_list(client: &ApiClient, args: ListArgs) -> Result<(), CliError> {
    let resp = list_issues(client, &args).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    if let Some(note) = pagination_note(&resp) {
        eprintln!("{note}");
    }
    Ok(())
}

/// The truncation warning the list commands print to stderr when the server
/// reports another page (`next_page_results: true`), so a caller piping
/// stdout still learns the list is incomplete. Stdout stays the bare
/// envelope. `None` on the final page — and on envelopes from servers old
/// enough to omit the field, which cannot be told apart from complete ones.
/// `pub(super)` so the sibling `page list` prints the same note.
pub(super) fn pagination_note(resp: &Value) -> Option<String> {
    if resp.get("next_page_results").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let shown = match (
        resp.get("count").and_then(Value::as_u64),
        resp.get("total_count").and_then(Value::as_u64),
    ) {
        (Some(count), Some(total)) => format!("{count} of {total} results"),
        _ => "more results available".to_string(),
    };
    let more = match resp.get("next_cursor").and_then(Value::as_str) {
        Some(cursor) if !cursor.is_empty() => format!("pass --cursor {cursor} for more"),
        _ => "pass --cursor from next_cursor for more".to_string(),
    };
    Some(format!("note: {shown}; {more}"))
}

const OPEN_STATE_GROUPS: &[&str] = &["backlog", "unstarted", "started", "review", "test"];
const CLOSED_STATE_GROUPS: &[&str] = &["completed", "cancelled"];
const STATE_GROUP_ORDER: &[&str] = &[
    "backlog",
    "unstarted",
    "started",
    "review",
    "test",
    "completed",
    "cancelled",
];

/// Expand a `--state-group` value into what the server expects.
///
/// Input is comma-separated tokens, case-insensitive, trimmed. Allowed
/// tokens are the concrete groups (`backlog`, `unstarted`, `started`,
/// `review`, `test`, `completed`, `cancelled`) and the shortcuts `open`,
/// `closed`, `all`. `open` → `backlog,unstarted,started,review,test`,
/// `closed` → `completed,cancelled`, `all` → `None` (no filter, today's
/// behaviour). Mixed tokens expand and de-duplicate, ordered by
/// `STATE_GROUP_ORDER`. If any token is `all`, the result is `None` — `all`
/// wins over other tokens because it means "everything".
fn expand_state_group_input(raw: &str) -> Result<Option<String>, CliError> {
    let tokens: Vec<String> = raw
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Err(CliError::new(
            EXIT_INVALID,
            "--state-group must not be empty",
        ));
    }
    const CONCRETE: &[&str] = STATE_GROUP_ORDER;
    for token in &tokens {
        if token != "open"
            && token != "closed"
            && token != "all"
            && !CONCRETE.contains(&token.as_str())
        {
            return Err(CliError::new(
                EXIT_INVALID,
                format!(
                    "unknown state group '{token}' (valid: backlog, unstarted, started, review, test, completed, cancelled, open, closed, all)"
                ),
            ));
        }
    }
    if tokens.iter().any(|t| t == "all") {
        return Ok(None);
    }
    let mut expanded: Vec<String> = Vec::new();
    for token in &tokens {
        match token.as_str() {
            "open" => {
                for g in OPEN_STATE_GROUPS {
                    if !expanded.iter().any(|e| e == g) {
                        expanded.push((*g).to_string());
                    }
                }
            }
            "closed" => {
                for g in CLOSED_STATE_GROUPS {
                    if !expanded.iter().any(|e| e == g) {
                        expanded.push((*g).to_string());
                    }
                }
            }
            other => {
                if !expanded.iter().any(|e| e == other) {
                    expanded.push(other.to_string());
                }
            }
        }
    }
    expanded.sort_by(|a, b| {
        let ia = STATE_GROUP_ORDER
            .iter()
            .position(|g| g == a)
            .unwrap_or(usize::MAX);
        let ib = STATE_GROUP_ORDER
            .iter()
            .position(|g| g == b)
            .unwrap_or(usize::MAX);
        ia.cmp(&ib)
    });
    Ok(Some(expanded.join(",")))
}

/// What the CLI prints as `state_group` to make the applied filter visible.
/// `None` means no state-group filter was applied (e.g. `--state` alone or
/// `--state-group all` — in the latter case the caller shows `"all"`).
fn visible_state_group(args: &ListArgs) -> Option<String> {
    // Default: no flags → open
    if args.state.is_none() && args.state_group.is_none() {
        return Some("open".to_string());
    }
    let raw = args.state_group.as_ref()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<String> = trimmed
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    // If the value expands to no filter (contains `all`), show `all`
    match expand_state_group_input(trimmed) {
        Ok(None) => Some("all".to_string()),
        Ok(Some(_expanded)) => {
            // If the input was a single alias, show the alias; otherwise show
            // the original token list so `open,completed` stays visible.
            if tokens.len() == 1 {
                Some(tokens[0].clone())
            } else {
                // Check if tokens are all concrete and just an identity list —
                // still show the original order as given.
                // If the input is pure concrete groups, show expanded (same).
                // Otherwise preserve input for alias-mixed cases.
                Some(tokens.join(","))
            }
        }
        Err(_) => Some(tokens.join(",")),
    }
}

/// Fetch one page of `pidash issue list`. Resolves `--parent PROJ-123` to a
/// UUID client-side (like `create --parent`); state filters are expanded
/// client-side and the `state_group` default is applied here.
pub async fn list_issues(client: &ApiClient, args: &ListArgs) -> Result<Value, CliError> {
    if args.project.trim().is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--project must not be empty"));
    }
    let parent = match args.parent.as_deref() {
        Some(p) if is_null_parent(p) => Some("null".to_string()),
        Some(p) => Some(resolve_parent_id(client, p).await?),
        None => None,
    };
    let query = build_list_query(args, parent)?;
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{query}",
        client.env.workspace_slug,
        args.project.trim()
    );
    let mut resp = client.get(&path).await?;
    if let Some(obj) = resp.as_object_mut() {
        if let Some(vis) = visible_state_group(args) {
            obj.insert("state_group".into(), Value::String(vis));
        } else {
            // No state_group filter was applied (explicit --state or --state-group all)
            // Show `all` for explicit all, otherwise omit? The spec example shows
            // `"state_group": "open"` for the default; for explicit --state we
            // keep the key absent so agents don't assume a state_group filter.
            // For `--state-group all` we show `"all"` via visible_state_group.
            // When visible is None due to explicit --state, don't insert.
            if args
                .state_group
                .as_deref()
                .map(|s| s.trim().eq_ignore_ascii_case("all"))
                .unwrap_or(false)
            {
                obj.insert("state_group".into(), Value::String("all".to_string()));
            }
        }
    }
    Ok(resp)
}

fn is_null_parent(parent: &str) -> bool {
    let p = parent.trim();
    p.eq_ignore_ascii_case("none") || p.eq_ignore_ascii_case("null")
}

/// Assemble the list query string from the args and the already-resolved
/// parent (`"null"` or a UUID). Pure so the flag → query-param contract is
/// unit-testable.
///
/// With neither `--state` nor `--state-group` the query filters to the open
/// groups (`backlog,unstarted,started,review,test`). An explicit `--state`
/// or `--state-group` disables that default and is applied verbatim (after
/// alias expansion for `--state-group`).
fn build_list_query(args: &ListArgs, parent: Option<String>) -> Result<String, CliError> {
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(c) = args.cursor.as_ref() {
        params.push(("cursor", c.clone()));
    }
    if let Some(n) = args.per_page {
        params.push(("per_page", n.to_string()));
    }
    if let Some(o) = args.order_by.as_ref() {
        params.push(("order_by", o.clone()));
    }

    let has_explicit_filter = args.state.is_some() || args.state_group.is_some();
    if let Some(v) = &args.state
        && v.trim().is_empty()
    {
        return Err(CliError::new(EXIT_INVALID, "--state must not be empty"));
    }
    if let Some(v) = &args.state_group
        && v.trim().is_empty()
    {
        return Err(CliError::new(
            EXIT_INVALID,
            "--state-group must not be empty",
        ));
    }

    // Preserve original order: state, state_group, then the rest.
    if let Some(v) = &args.state {
        params.push(("state", v.trim().to_string()));
    }
    if !has_explicit_filter {
        // Default: open only.
        params.push(("state_group", OPEN_STATE_GROUPS.join(",")));
    } else if let Some(raw) = &args.state_group {
        match expand_state_group_input(raw)? {
            Some(expanded) => params.push(("state_group", expanded)),
            None => { /* `all` → no filter, omit param (today's behaviour) */ }
        }
    }
    // When only `--state` is given (no `--state-group`), no state_group is sent —
    // the explicit `--state` disables the default per proposal.

    let rest_filters = [
        ("labels", "--label", &args.label),
        ("priority", "--priority", &args.priority),
        ("fields", "--fields", &args.fields),
    ];
    for (key, flag, value) in rest_filters {
        if let Some(v) = value {
            let v = v.trim();
            if v.is_empty() {
                return Err(CliError::new(
                    EXIT_INVALID,
                    format!("{flag} must not be empty"),
                ));
            }
            params.push((key, v.to_string()));
        }
    }

    if let Some(p) = parent {
        params.push(("parent", p));
    }
    Ok(build_query_string(&params))
}

/// Build a query-string suffix (`?k=v&...`) with percent-encoded values.
/// Returns an empty string when there are no params.
///
/// `pub(super)` so sibling subcommands (`page`) build their list query the
/// same way rather than re-implementing the encoding.
pub(super) fn build_query_string(params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let pairs: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode_value(v)))
        .collect();
    format!("?{}", pairs.join("&"))
}

/// Percent-encode bytes outside the unreserved set (RFC 3986 §2.3) for use in
/// query-string values, or as one URL path segment (`/`, `?`, `#` and `%`
/// are all encoded). Inline so we don't add a dep just for this one site.
pub(super) fn percent_encode_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Resolve the description source. `--description-file -` reads `stdin`;
/// `None` when neither flag was given. An inline `--description ""` is passed
/// through (it clears the body), but an empty file or empty stdin is an error:
/// it almost always means a failed pipe or a wrong path, not an intent to
/// clear the description.
fn load_description(
    args: &DescriptionArgs,
    mut stdin: impl Read,
) -> Result<Option<String>, CliError> {
    let (body, source) = match (&args.description, &args.description_file) {
        (Some(body), _) => return Ok(Some(body.clone())),
        (None, None) => return Ok(None),
        (None, Some(path)) if path == Path::new("-") => {
            let mut buf = String::new();
            stdin.read_to_string(&mut buf).map_err(|e| {
                CliError::new(
                    EXIT_UNKNOWN,
                    format!("failed reading description from stdin: {e}"),
                )
            })?;
            (buf, "stdin".to_string())
        }
        (None, Some(path)) => {
            let body = std::fs::read_to_string(path).map_err(|e| {
                CliError::new(
                    EXIT_INVALID,
                    format!("failed reading description file {}: {e}", path.display()),
                )
            })?;
            (body, path.display().to_string())
        }
    };
    if body.trim().is_empty() {
        return Err(CliError::new(
            EXIT_INVALID,
            format!("--description-file {source} is empty"),
        ));
    }
    Ok(Some(body))
}

/// The `parent`-field mutation requested by a `pidash issue patch`.
///
/// `clap`'s `conflicts_with` guarantees `--parent` and `--clear-parent` are
/// never both present, so these three variants are exhaustive.
enum ParentPatch {
    /// `--parent` given; the resolved parent issue UUID.
    Set(String),
    /// `--clear-parent` given; detach the parent by sending `parent: null`.
    Clear,
    /// Neither flag given; leave the parent untouched.
    Unchanged,
}

enum WorkTypePatch {
    /// `--work-type` given; the work-type key (validated server-side).
    Set(String),
    /// `--clear-work-type` given; inherit the project default by sending
    /// `work_type: null`.
    Clear,
    /// Neither flag given; leave the work type untouched.
    Unchanged,
}

pub async fn cmd_patch(client: &ApiClient, args: PatchArgs) -> Result<(), CliError> {
    let description = load_description(&args.description, std::io::stdin())?;
    // Resolve issue first — we always need project_id for the mutating PATCH URL.
    let issue = resolve_issue(client, &args.identifier).await?;

    let state_uuid = match args.state.as_deref() {
        Some(state) if looks_like_uuid(state) => Some(state.to_string()),
        Some(state) => Some(resolve_state_name(client, &issue.project_id, state).await?),
        None => None,
    };

    let parent = if args.clear_parent {
        ParentPatch::Clear
    } else if let Some(ref parent) = args.parent {
        ParentPatch::Set(resolve_parent_id(client, parent).await?)
    } else {
        ParentPatch::Unchanged
    };

    let labels = resolve_label_patch(client, &issue, &args).await?;

    let runner = if args.clear_runner {
        RunnerPatch::Clear
    } else if let Some(ref runner) = args.runner {
        RunnerPatch::Set(resolve_runner_ref(client, &issue.project_id, runner).await?)
    } else {
        RunnerPatch::Unchanged
    };
    let assigned_pod = match args.pod.as_deref() {
        Some(pod) => Some(resolve_pod_ref(client, &issue.project_id, pod).await?),
        None => None,
    };
    let execution_target = ExecutionTargetPatch {
        pod: assigned_pod,
        runner,
    };
    let work_type = if args.clear_work_type {
        WorkTypePatch::Clear
    } else if let Some(ref key) = args.work_type {
        let key = key.trim();
        if key.is_empty() {
            return Err(CliError::new(EXIT_INVALID, "--work-type must not be empty"));
        }
        WorkTypePatch::Set(key.to_string())
    } else {
        WorkTypePatch::Unchanged
    };

    let assignee_ids = if args.clear_assignees {
        Some(Vec::new())
    } else if !args.assignee.is_empty() {
        Some(resolve_assignees(client, &issue.project_id, &args.assignee).await?)
    } else {
        None
    };

    let state_uuid_req = state_uuid.clone();
    let body = build_patch_body(
        args.title.as_deref(),
        description.as_deref(),
        args.priority.as_deref(),
        state_uuid,
        parent,
        labels,
        args.git_work_branch.as_deref(),
        execution_target,
        work_type,
        assignee_ids.clone(),
    )?;

    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let resp = client.patch(&path, &Value::Object(body)).await?;
    let resp = annotate_state_patch(
        resp,
        &issue.raw,
        state_uuid_req.as_deref(),
        &args.identifier,
    );
    let resp = annotate_assignees(resp, assignee_ids.as_deref());
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// The state UUID on a work-item payload: a plain UUID string, or the `id`
/// of an expanded `state` object.
fn payload_state_id(raw: &Value) -> Option<&str> {
    let state = raw.get("state")?;
    state
        .as_str()
        .or_else(|| state.get("id").and_then(Value::as_str))
}

/// Flag a `--state` patch that named the state the issue was already in.
///
/// The server starts agent work on a state *transition*; a patch that leaves
/// the state where it was changes nothing, so no run is queued. Without a
/// note the caller sees the same 200 as a real move and waits for a run that
/// never comes — typically when re-patching an In Progress issue whose
/// earlier run stopped itself to wait on a blocker (PDASHOSS01-406). Adds a
/// `state_unchanged` object (`dispatch_expected: false`, reason, the state,
/// and a hint naming `run-ai`) and leaves the server payload otherwise intact.
/// Says nothing when no state was requested or the prior state is unknown.
///
/// Advisory only: the comparison is against the state read by the pre-patch
/// GET, not the server's own prev/new check at save time. If another client
/// moved the issue in between, this patch is a real transition and may queue
/// a run, so the note says "expected", never that nothing was dispatched.
fn annotate_state_patch(
    mut resp: Value,
    prior: &Value,
    requested_state: Option<&str>,
    identifier: &str,
) -> Value {
    let (Some(requested), Some(before)) = (requested_state, payload_state_id(prior)) else {
        return resp;
    };
    if !requested.eq_ignore_ascii_case(before) {
        return resp;
    }
    if let Value::Object(map) = &mut resp {
        map.insert(
            "state_unchanged".to_string(),
            serde_json::json!({
                // Advisory (see above): derived from the pre-patch read.
                "dispatch_expected": false,
                "reason": "state_unchanged",
                "state": before,
                "hint": format!(
                    "The work item was already in this state when read just before the patch, so this patch is not expected to fire a state transition or queue an agent run (unless another client changed the state in between). If no run is active and you are allowed to start runs, `pidash issue run-ai {identifier}` starts one."
                ),
            }),
        );
    }
    resp
}

/// Work out the final label set a `pidash issue patch` should send, or `None`
/// when no label flag was given.
///
/// `--label` / `--clear-labels` state the set outright. `--add-label` /
/// `--remove-label` are relative, so they need the issue's current labels:
/// the API replaces the whole set on every write, and there is no
/// add-one/remove-one route. The current set comes from the by-identifier GET
/// `cmd_patch` already made, so the merge costs no extra request.
async fn resolve_label_patch(
    client: &ApiClient,
    issue: &ResolvedIssue,
    args: &PatchArgs,
) -> Result<Option<Vec<String>>, CliError> {
    if args.clear_labels {
        return Ok(Some(Vec::new()));
    }
    if let Some(labels) = args.label.as_deref() {
        return Ok(Some(
            resolve_label_refs(client, &issue.project_id, labels).await?,
        ));
    }
    if args.add_label.is_empty() && args.remove_label.is_empty() {
        return Ok(None);
    }

    let current = current_label_ids(&issue.raw)?;
    // Each flag is repeatable and each occurrence may itself be
    // comma-separated, so `--add-label bug --add-label a,b` and
    // `--add-label bug,a,b` mean the same thing. Both flags resolve against a
    // single label-list fetch.
    let mut resolved = resolve_label_ref_groups(
        client,
        &issue.project_id,
        &[&args.add_label.join(","), &args.remove_label.join(",")],
    )
    .await?;
    let remove = resolved.remove(1);
    let add = resolved.remove(0);
    Ok(Some(merge_labels(&current, &add, &remove)?))
}

/// Read the issue's current label UUIDs out of the by-identifier payload.
///
/// The serializer emits `labels` as a list of UUID strings. If it is missing
/// we refuse rather than defaulting to "no labels": treating an unknown set as
/// empty would let `--remove-label` silently strip every other label off the
/// issue.
fn current_label_ids(raw: &Value) -> Result<Vec<String>, CliError> {
    let labels = raw.get("labels").and_then(Value::as_array).ok_or_else(|| {
        CliError::new(
            EXIT_SERVER,
            "work item payload carries no 'labels' list, so --add-label/--remove-label cannot tell what is already attached",
        )
        .with_detail("pass --label with the full set instead".to_string())
    })?;
    Ok(labels
        .iter()
        .filter_map(|l| {
            // Non-expanded payloads are plain UUID strings; an `expand=labels`
            // payload would be objects. Accept both.
            l.as_str()
                .map(str::to_string)
                .or_else(|| l.get("id").and_then(Value::as_str).map(str::to_string))
        })
        .collect())
}

/// Apply `--add-label` / `--remove-label` to the current set, preserving the
/// issue's existing label order so an unrelated reorder never shows up in the
/// activity feed. Pure so the merge rules are unit-testable.
fn merge_labels(
    current: &[String],
    add: &[String],
    remove: &[String],
) -> Result<Vec<String>, CliError> {
    // A label in both flags has no defensible outcome — whichever we applied
    // last would be a silent coin flip on the caller's intent.
    if let Some(conflict) = add.iter().find(|id| remove.contains(id)) {
        return Err(CliError::new(
            EXIT_INVALID,
            format!("label {conflict} is in both --add-label and --remove-label"),
        ));
    }
    let mut out: Vec<String> = current
        .iter()
        .filter(|id| !remove.contains(id))
        .cloned()
        .collect();
    for id in add {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    Ok(out)
}

/// Assemble the `work-items` PATCH body from already-resolved values, enforcing
/// the "at least one mutation" guard. Kept pure (no network) so the body
/// contract — including `parent: null` for `--clear-parent`, `labels: []` for
/// `--clear-labels`, and the fact that either alone satisfies the guard — is
/// unit-testable.
/// The dedicated-runner mutation requested by a `pidash issue patch`.
///
/// `clap`'s `conflicts_with` guarantees `--runner` and `--clear-runner` are
/// never both present, so these three variants are exhaustive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerPatch {
    /// `--runner` given; the resolved runner UUID.
    Set(String),
    /// `--clear-runner` given; return the issue to "any runner in the pod".
    Clear,
    /// Neither flag given; leave the dedicated runner untouched.
    Unchanged,
}

/// The execution-target mutation (`--pod` / `--runner` / `--clear-runner`).
///
/// A `--pod` without `--runner` clears the dedicated runner (design §13.1);
/// with `--runner` the two must agree (the server validates, E2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionTargetPatch {
    pub pod: Option<String>,
    pub runner: RunnerPatch,
}

#[allow(clippy::too_many_arguments)]
fn build_patch_body(
    title: Option<&str>,
    description: Option<&str>,
    priority: Option<&str>,
    state_uuid: Option<String>,
    parent: ParentPatch,
    label_uuids: Option<Vec<String>>,
    git_work_branch: Option<&str>,
    execution_target: ExecutionTargetPatch,
    work_type: WorkTypePatch,
    assignee_ids: Option<Vec<String>>,
) -> Result<Map<String, Value>, CliError> {
    let mut body: Map<String, Value> = Map::new();

    if let Some(title) = title {
        body.insert("name".into(), Value::String(title.to_string()));
    }
    if let Some(desc) = description {
        // Same contract as `build_create_body`: the server converts the
        // markdown and stores it in `description_html`.
        body.insert(
            "description_markdown".into(),
            Value::String(desc.to_string()),
        );
    }
    if let Some(prio) = priority {
        body.insert("priority".into(), Value::String(prio.to_string()));
    }
    if let Some(uuid) = state_uuid {
        body.insert("state".into(), Value::String(uuid));
    }
    match parent {
        ParentPatch::Set(uuid) => {
            body.insert("parent".into(), Value::String(uuid));
        }
        ParentPatch::Clear => {
            body.insert("parent".into(), Value::Null);
        }
        ParentPatch::Unchanged => {}
    }
    // An empty array is a real mutation (`--clear-labels` detaches everything),
    // so it must land in the body and satisfy the guard below.
    if let Some(uuids) = label_uuids {
        body.insert("labels".into(), label_array(uuids));
    }

    // An empty string is a real mutation too: it clears the recorded branch.
    if let Some(branch) = git_work_branch {
        body.insert("git_work_branch".into(), Value::String(branch.to_string()));
    }
    if let Some(pod) = execution_target.pod {
        // v1 field name for the pod assignment.
        body.insert("assigned_pod".into(), Value::String(pod));
    }
    match execution_target.runner {
        RunnerPatch::Set(runner) => {
            body.insert("assigned_runner".into(), Value::String(runner));
        }
        RunnerPatch::Clear => {
            body.insert("assigned_runner".into(), Value::Null);
        }
        RunnerPatch::Unchanged => {
            // `--pod` without `--runner` returns the issue to "any runner
            // in the pod" (§13.1); otherwise the runner is untouched.
            if body.contains_key("assigned_pod") {
                body.insert("assigned_runner".into(), Value::Null);
            }
        }
    }
    match work_type {
        WorkTypePatch::Set(key) => {
            body.insert("work_type".into(), Value::String(key));
        }
        WorkTypePatch::Clear => {
            body.insert("work_type".into(), Value::Null);
        }
        WorkTypePatch::Unchanged => {}
    }
    // Like labels, an empty array is a real mutation (`--clear-assignees`).
    if let Some(ids) = assignee_ids {
        body.insert("assignees".into(), string_array(ids));
    }

    if body.is_empty() {
        return Err(CliError::new(
            EXIT_INVALID,
            "at least one of --state/--title/--description/--description-file/--priority/--parent/--clear-parent/--label/--add-label/--remove-label/--clear-labels/--git-work-branch/--runner/--clear-runner/--pod/--work-type/--clear-work-type/--assignee/--clear-assignees is required",
        ));
    }

    Ok(body)
}

async fn cmd_attach_review(client: &ApiClient, args: AttachReviewArgs) -> Result<(), CliError> {
    let url = args.url.trim();
    if url.is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--url must not be empty"));
    }

    // Resolve issue first — we need project_id for the work-item-scoped URL.
    let issue = resolve_issue(client, &args.identifier).await?;

    let mut body: Map<String, Value> = Map::new();
    body.insert("url".into(), Value::String(url.to_string()));

    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/code-reviews/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let resp = client.post(&path, &Value::Object(body)).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// Build the ordered (key, value) param list for `pidash issue search`.
///
/// Pulled out of `cmd_search` so the URL contract is testable without a
/// network round-trip — the order matters because `build_query_string`
/// preserves it, and the agent prompt fragment documents specific
/// flag names.
///
/// Returns `Err(CliError)` if the trimmed query is empty (the only
/// pre-flight validation; `status` / `sort` / `since` validation is the
/// server's job, so the same string gets a 400 response that the agent
/// can parse).
fn build_search_params(args: &SearchArgs) -> Result<Vec<(&'static str, String)>, CliError> {
    let q = args.query.trim();
    if q.is_empty() {
        return Err(CliError::new(
            EXIT_INVALID,
            "search query must not be empty",
        ));
    }

    let mut params: Vec<(&'static str, String)> = vec![("q", q.to_string())];
    if let Some(p) = args
        .project
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        params.push(("project", p.to_string()));
    }
    // `--state-group` is an alias for `--status` (consistency with `issue list`):
    // `open|closed|all` map directly to the server's `status` param.
    let effective_status = args
        .state_group
        .as_ref()
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| args.status.clone());
    if effective_status != "all" {
        if effective_status != "open" && effective_status != "closed" && effective_status != "all" {
            return Err(CliError::new(
                EXIT_INVALID,
                format!("unknown status '{effective_status}' (valid: open, closed, all)"),
            ));
        }
        params.push(("status", effective_status));
    }
    if let Some(since) = args.since.as_ref() {
        params.push(("since", since.clone()));
    }
    if let Some(limit) = args.limit {
        params.push(("limit", limit.to_string()));
    }
    if let Some(sort) = args.sort.as_ref() {
        params.push(("sort", sort.clone()));
    }
    Ok(params)
}

async fn cmd_search(client: &ApiClient, args: SearchArgs) -> Result<(), CliError> {
    let params = build_search_params(&args)?;
    let query = build_query_string(&params);
    let path = format!(
        "workspaces/{}/work-items/search/advanced/{query}",
        client.env.workspace_slug
    );
    let resp = client.get(&path).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

async fn cmd_move(client: &ApiClient, args: MoveArgs) -> Result<(), CliError> {
    if args.project.trim().is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--project must not be empty"));
    }
    let issue = resolve_issue(client, &args.identifier).await?;
    let body = serde_json::json!({ "project": args.project });
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/move/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let resp = client.post(&path, &body).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

async fn cmd_re_tick(client: &ApiClient, identifier: &str) -> Result<(), CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/re-tick/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    // The server applies the guardrails (ticking state + exhausted budget)
    // and reports `granted: false` with a reason when nothing changed, so a
    // no-op is a normal 200 rather than an error.
    let resp = client.post(&path, &serde_json::json!({})).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// Build the token-API path for `POST .../work-items/<id>/wait/`.
fn wait_path(workspace_slug: &str, project_id: &str, issue_id: &str) -> String {
    format!("workspaces/{workspace_slug}/projects/{project_id}/work-items/{issue_id}/wait/")
}

async fn cmd_wait(client: &ApiClient, identifier: &str) -> Result<(), CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let path = wait_path(&client.env.workspace_slug, &issue.project_id, &issue.id);
    // The server applies the allowance and reports `applied: false` with a
    // machine-readable `reason` when nothing changed, so a refused wait is a
    // normal 200 rather than an error — the agent is yielding either way and
    // must not be derailed by a non-zero exit.
    let resp = client.post(&path, &serde_json::json!({})).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// Build the token-API path for `POST .../work-items/<id>/run-ai/`.
/// The `run-ai` POST body. Pure so the `pod_once` contract (send
/// `pin: "pod_once"` only when asked; otherwise the empty body the server
/// has always accepted) is unit-testable.
fn run_ai_body(pod_once: bool) -> Value {
    if pod_once {
        serde_json::json!({ "pin": "pod_once" })
    } else {
        serde_json::json!({})
    }
}

fn run_ai_path(workspace_slug: &str, project_id: &str, issue_id: &str) -> String {
    format!("workspaces/{workspace_slug}/projects/{project_id}/work-items/{issue_id}/run-ai/")
}

async fn cmd_run_ai(client: &ApiClient, identifier: &str, pod_once: bool) -> Result<(), CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let path = run_ai_path(&client.env.workspace_slug, &issue.project_id, &issue.id);
    // 201 returns the dispatched run; a 409 (nothing dispatched — active run,
    // no pod, no eligible runner, or a dedicated-runner refusal such as
    // `assigned_runner_offline` with its `pause_reason` and `options`) or a
    // 403 (requested from inside the issue's own active agent run) is
    // surfaced by `client.post` as a `CliError` whose detail carries the
    // response body — including the machine-readable `reason` — and `?`
    // propagates it to a non-zero exit via `report_error`.
    let resp = client.post(&path, &run_ai_body(pod_once)).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// Which relation write `relate_issue` performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationOp {
    Relate,
    Unrelate,
}

async fn cmd_relate(client: &ApiClient, args: RelateArgs, op: RelationOp) -> Result<(), CliError> {
    let (relation_type, refs) = args.relation()?;
    let resp = relate_issue(client, &args.identifier, relation_type, &refs, op).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// `POST .../work-items/<id>/relations/{relate,unrelate}/`. The related issues
/// go to the server as given (identifiers or UUIDs): it resolves them within
/// what the caller can see and refuses the whole request (404, `unresolved`)
/// if any is missing, so nothing is half-written.
pub async fn relate_issue(
    client: &ApiClient,
    identifier: &str,
    relation_type: &str,
    related: &[String],
    op: RelationOp,
) -> Result<Value, CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let action = match op {
        RelationOp::Relate => "relate",
        RelationOp::Unrelate => "unrelate",
    };
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/relations/{action}/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let body = serde_json::json!({ "relation_type": relation_type, "issues": related });
    client.post(&path, &body).await
}

async fn cmd_relations(client: &ApiClient, identifier: &str) -> Result<(), CliError> {
    let resp = issue_relations(client, identifier).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// `GET .../work-items/<id>/relations/grouped/` — `{issue, relations}`.
pub async fn issue_relations(client: &ApiClient, identifier: &str) -> Result<Value, CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/relations/grouped/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    client.get(&path).await
}

async fn cmd_tree(client: &ApiClient, args: TreeArgs) -> Result<(), CliError> {
    let resp = issue_tree(client, &args.identifier, args.recursive, args.open).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

/// `GET .../work-items/<id>/tree/[?recursive=true]` — the parent, its
/// children and the state-group rollup. With `open_only` the `children`
/// list keeps only items outside the closed groups; `rollup` is untouched.
pub async fn issue_tree(
    client: &ApiClient,
    identifier: &str,
    recursive: bool,
    open_only: bool,
) -> Result<Value, CliError> {
    let issue = resolve_issue(client, identifier).await?;
    let path = tree_path(
        &client.env.workspace_slug,
        &issue.project_id,
        &issue.id,
        recursive,
    );
    let mut resp = client.get(&path).await?;
    if open_only {
        keep_open_children(&mut resp);
    }
    Ok(resp)
}

fn tree_path(workspace_slug: &str, project_id: &str, issue_id: &str, recursive: bool) -> String {
    let query = if recursive { "?recursive=true" } else { "" };
    format!("workspaces/{workspace_slug}/projects/{project_id}/work-items/{issue_id}/tree/{query}")
}

/// Drop closed children (`completed` / `cancelled`) from a tree payload.
fn keep_open_children(resp: &mut Value) {
    if let Some(children) = resp.get_mut("children").and_then(Value::as_array_mut) {
        children.retain(|child| {
            !matches!(
                child.get("state_group").and_then(Value::as_str),
                Some("completed" | "cancelled")
            )
        });
    }
}

#[cfg(test)]
mod tests {
    // ---- PDASHOSS01-406: a same-state patch dispatches nothing -----------

    #[test]
    fn same_state_patch_is_annotated_with_run_ai_hint() {
        // The issue's earlier run stopped itself waiting on a blocker and left
        // it In Progress; the caller re-patches it to In Progress. The server
        // fires no transition (the state did not change), so the output must
        // say so and point at run-ai.
        let in_progress = "11111111-2222-3333-4444-555555555555";
        let prior = json!({"id": "i1", "state": in_progress});
        let resp = json!({"id": "i1", "state": in_progress, "name": "Task"});
        let out = annotate_state_patch(resp, &prior, Some(&in_progress.to_uppercase()), "ENG-7");
        let note = &out["state_unchanged"];
        assert_eq!(note["dispatch_expected"], json!(false));
        assert_eq!(note["reason"], json!("state_unchanged"));
        assert_eq!(note["state"], json!(in_progress));
        let hint = note["hint"].as_str().unwrap();
        assert!(hint.contains("pidash issue run-ai ENG-7"), "{hint}");
        // The server payload itself is kept intact.
        assert_eq!(out["name"], json!("Task"));
    }

    #[test]
    fn same_state_patch_reads_expanded_state_objects() {
        let s = "11111111-2222-3333-4444-555555555555";
        let prior = json!({"state": {"id": s, "name": "In Progress"}});
        let out = annotate_state_patch(json!({"state": s}), &prior, Some(s), "ENG-7");
        assert!(out.get("state_unchanged").is_some());
    }

    #[test]
    fn real_state_change_or_no_state_flag_is_not_annotated() {
        let todo = "aaaaaaaa-2222-3333-4444-555555555555";
        let in_progress = "11111111-2222-3333-4444-555555555555";
        let prior = json!({"state": todo});
        let changed = annotate_state_patch(
            json!({"state": in_progress}),
            &prior,
            Some(in_progress),
            "ENG-7",
        );
        assert!(changed.get("state_unchanged").is_none());
        let no_state = annotate_state_patch(json!({"state": todo}), &prior, None, "ENG-7");
        assert!(no_state.get("state_unchanged").is_none());
        // Unknown prior state: say nothing rather than guess.
        let unknown = annotate_state_patch(json!({"state": todo}), &json!({}), Some(todo), "ENG-7");
        assert!(unknown.get("state_unchanged").is_none());
    }

    use super::*;
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn percent_encode_value_passes_unreserved() {
        assert_eq!(percent_encode_value("ENG-42_v1.0~beta"), "ENG-42_v1.0~beta");
    }

    #[test]
    fn percent_encode_value_encodes_query_separators() {
        // `=`, `&`, `+`, ` ` would otherwise corrupt the query-string parse.
        assert_eq!(percent_encode_value("a=b&c+d e"), "a%3Db%26c%2Bd%20e");
    }

    #[test]
    fn percent_encode_value_encodes_multibyte_utf8() {
        // π = 0xCF 0x80
        assert_eq!(percent_encode_value("π"), "%CF%80");
    }

    #[test]
    fn build_query_string_empty_yields_empty() {
        assert_eq!(build_query_string(&[]), "");
    }

    // --- pagination note ---------------------------------------------------

    #[test]
    fn pagination_note_fires_only_when_the_server_reports_another_page() {
        let truncated = json!({
            "count": 1000, "total_count": 4200,
            "next_cursor": "1000:1:0", "next_page_results": true,
        });
        assert_eq!(
            pagination_note(&truncated).as_deref(),
            Some("note: 1000 of 4200 results; pass --cursor 1000:1:0 for more")
        );

        let last_page = json!({
            "count": 200, "total_count": 4200,
            "next_cursor": "1000:5:0", "next_page_results": false,
        });
        assert_eq!(pagination_note(&last_page), None);
    }

    #[test]
    fn pagination_note_stays_silent_when_the_field_is_absent() {
        // Servers predating `next_page_results` in the envelope: a complete
        // list and a truncated one are indistinguishable, so say nothing.
        assert_eq!(
            pagination_note(&json!({"count": 1000, "results": []})),
            None
        );
    }

    #[test]
    fn pagination_note_degrades_gracefully_on_partial_envelopes() {
        let no_counts = json!({"next_page_results": true, "next_cursor": "1000:1:0"});
        assert_eq!(
            pagination_note(&no_counts).as_deref(),
            Some("note: more results available; pass --cursor 1000:1:0 for more")
        );

        let no_cursor = json!({"next_page_results": true, "count": 1000, "total_count": 4200});
        assert_eq!(
            pagination_note(&no_cursor).as_deref(),
            Some("note: 1000 of 4200 results; pass --cursor from next_cursor for more")
        );
    }

    // --- description source ----------------------------------------------

    const NO_STDIN: &[u8] = b"";

    fn desc_file(path: impl Into<PathBuf>) -> DescriptionArgs {
        DescriptionArgs {
            description: None,
            description_file: Some(path.into()),
        }
    }

    #[test]
    fn load_description_none_when_no_flag() {
        let args = DescriptionArgs {
            description: None,
            description_file: None,
        };
        assert_eq!(load_description(&args, NO_STDIN).expect("ok"), None);
    }

    #[test]
    fn load_description_inline_passes_through_even_when_empty() {
        // `--description ""` is the documented way to clear a body.
        let args = DescriptionArgs {
            description: Some(String::new()),
            description_file: None,
        };
        assert_eq!(
            load_description(&args, NO_STDIN).expect("ok").as_deref(),
            Some("")
        );
    }

    #[test]
    fn load_description_reads_the_named_file_verbatim() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("body.md");
        let md = "# Heading\n\n- [ ] one\n  - nested\n";
        std::fs::write(&path, md).expect("write");
        assert_eq!(
            load_description(&desc_file(path), NO_STDIN)
                .expect("body")
                .as_deref(),
            Some(md)
        );
    }

    #[test]
    fn load_description_dash_reads_stdin() {
        let body = load_description(&desc_file("-"), &b"## From stdin\n"[..]).expect("body");
        assert_eq!(body.as_deref(), Some("## From stdin\n"));
    }

    #[test]
    fn load_description_empty_file_is_invalid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.md");
        std::fs::write(&path, "  \n\n").expect("write");
        let err = load_description(&desc_file(path), NO_STDIN).expect_err("empty file");
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("is empty"), "{}", err.message);
    }

    #[test]
    fn load_description_empty_stdin_is_invalid() {
        let err = load_description(&desc_file("-"), NO_STDIN).expect_err("empty stdin");
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("stdin is empty"), "{}", err.message);
    }

    #[test]
    fn load_description_missing_file_is_invalid() {
        let err = load_description(&desc_file("/nonexistent/pidash/body.md"), NO_STDIN)
            .expect_err("missing file");
        assert_eq!(err.exit_code, EXIT_INVALID);
    }

    #[test]
    fn build_create_body_sends_description_markdown_verbatim() {
        let md = "# Title\n\n- [x] done";
        let body = build_create_body(
            "T".to_string(),
            Some(md),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            body.get("description_markdown").and_then(Value::as_str),
            Some(md)
        );
        // The server owns conversion; the CLI must not also send HTML.
        assert!(!body.contains_key("description_html"));
    }

    #[test]
    fn build_patch_body_sends_description_markdown_and_satisfies_guard() {
        let body = build_patch_body(
            None,
            Some("| a |\n|---|\n| 1 |"),
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("description alone is a valid mutation");
        assert_eq!(
            body.get("description_markdown").and_then(Value::as_str),
            Some("| a |\n|---|\n| 1 |")
        );
        assert!(!body.contains_key("description_html"));
    }

    #[test]
    fn build_patch_body_sends_git_work_branch_and_satisfies_guard() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            Some("pi-dash/eng-42"),
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("a work branch alone is a valid mutation");
        assert_eq!(
            body.get("git_work_branch").and_then(Value::as_str),
            Some("pi-dash/eng-42")
        );
        assert_eq!(body.len(), 1);

        // An explicit empty value clears the recorded branch.
        let cleared = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            Some(""),
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("clearing is a valid mutation");
        assert_eq!(
            cleared.get("git_work_branch").and_then(Value::as_str),
            Some("")
        );
    }

    #[derive(Debug, clap::Parser)]
    struct CreateArgsHarness {
        #[command(flatten)]
        args: CreateArgs,
    }

    #[test]
    fn create_description_and_description_file_conflict() {
        let err = CreateArgsHarness::try_parse_from([
            "create",
            "--title",
            "T",
            "--description",
            "x",
            "--description-file",
            "-",
        ])
        .expect_err("--description and --description-file are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn create_output_defaults_to_json_and_accepts_id() {
        let parsed = CreateArgsHarness::try_parse_from(["create", "--title", "T"]).unwrap();
        assert_eq!(parsed.args.output, CreateOutput::Json);
        let parsed =
            CreateArgsHarness::try_parse_from(["create", "--title", "T", "--output", "id"])
                .unwrap();
        assert_eq!(parsed.args.output, CreateOutput::Id);
        let err = CreateArgsHarness::try_parse_from(["create", "--title", "T", "--output", "yaml"])
            .expect_err("unknown output");
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn project_identifier_from_url_reads_the_browse_key() {
        let url = "https://app.example/acme/browse/ENG-123";
        assert_eq!(project_identifier_from_url(url, 123), Some("ENG"));
        assert_eq!(
            project_identifier_from_url(&format!("{url}/"), 123),
            Some("ENG")
        );
        assert_eq!(
            project_identifier_from_url("https://x/acme/browse/ÉQUIPE-7", 7),
            Some("ÉQUIPE")
        );
    }

    #[test]
    fn project_identifier_from_url_rejects_other_shapes() {
        // Key for a different sequence, no browse segment, no prefix.
        assert_eq!(
            project_identifier_from_url("https://x/acme/browse/ENG-12", 123),
            None
        );
        assert_eq!(
            project_identifier_from_url("https://x/acme/ENG-123", 123),
            None
        );
        assert_eq!(
            project_identifier_from_url("https://x/acme/browse/-123", 123),
            None
        );
        assert_eq!(
            project_identifier_from_url("https://x/acme/browse/ENG/-123", 123),
            None
        );
    }

    #[test]
    fn with_identifier_builds_proj_seq_and_keeps_the_payload() {
        let created = with_identifier(
            serde_json::json!({"id": "u", "sequence_id": 7, "url": "https://x/a/browse/ENG-7"}),
            "ENG",
        );
        assert_eq!(
            created,
            serde_json::json!({
                "id": "u",
                "sequence_id": 7,
                "url": "https://x/a/browse/ENG-7",
                "identifier": "ENG-7",
            })
        );
    }

    #[test]
    fn with_identifier_leaves_server_identifier_and_missing_sequence_alone() {
        let server = serde_json::json!({"sequence_id": 7, "identifier": "OPS-7"});
        assert_eq!(with_identifier(server.clone(), "ENG"), server);
        let no_seq = serde_json::json!({"id": "u"});
        assert_eq!(with_identifier(no_seq.clone(), "ENG"), no_seq);
    }

    #[test]
    fn create_description_file_parses() {
        let parsed = CreateArgsHarness::try_parse_from([
            "create",
            "--title",
            "T",
            "--description-file",
            "-",
        ])
        .unwrap();
        assert_eq!(
            parsed.args.description.description_file.as_deref(),
            Some(Path::new("-"))
        );
        assert!(parsed.args.description.description.is_none());
    }

    #[test]
    fn patch_description_and_description_file_conflict() {
        let err = PatchArgsHarness::try_parse_from([
            "patch",
            "PROJ-1",
            "--description-file",
            "body.md",
            "--description",
            "x",
        ])
        .expect_err("--description and --description-file are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_query_string_joins_and_encodes() {
        let params = vec![
            ("cursor", "abc=def&ghi".to_string()),
            ("per_page", "50".to_string()),
        ];
        assert_eq!(
            build_query_string(&params),
            "?cursor=abc%3Ddef%26ghi&per_page=50"
        );
    }

    #[test]
    fn build_list_query_without_filters_defaults_to_open() {
        let args = ListArgs {
            project: "ENG".into(),
            per_page: Some(10),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?per_page=10&state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest"
        );
    }

    #[test]
    fn build_list_query_open_expands() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("open".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest"
        );
    }

    #[test]
    fn build_list_query_closed_expands() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("closed".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=completed%2Ccancelled"
        );
    }

    #[test]
    fn build_list_query_all_omits_filter() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("all".into()),
            ..Default::default()
        };
        assert_eq!(build_list_query(&args, None).unwrap(), "");
        // With an additional param, `all` still omits state_group.
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("all".into()),
            per_page: Some(5),
            ..Default::default()
        };
        assert_eq!(build_list_query(&args, None).unwrap(), "?per_page=5");
    }

    #[test]
    fn build_list_query_mixed_alias_and_concrete_expands() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("open,completed".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest%2Ccompleted"
        );
    }

    #[test]
    fn build_list_query_mixed_open_closed_deduplicates() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("open,closed".into()),
            ..Default::default()
        };
        // open + closed = all 7 concrete groups, canonical order.
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest%2Ccompleted%2Ccancelled"
        );
    }

    #[test]
    fn build_list_query_explicit_state_disables_default() {
        let args = ListArgs {
            project: "ENG".into(),
            state: Some("Backlog".into()),
            ..Default::default()
        };
        assert_eq!(build_list_query(&args, None).unwrap(), "?state=Backlog");
    }

    #[test]
    fn build_list_query_explicit_state_group_disables_default() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("cancelled".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=cancelled"
        );
    }

    #[test]
    fn build_list_query_state_and_state_group_both_apply() {
        // Explicit both: no default, state kept verbatim, state_group expanded.
        let args = ListArgs {
            project: "ENG".into(),
            state: Some("Backlog".into()),
            state_group: Some("open".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state=Backlog&state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest"
        );
    }

    #[test]
    fn build_list_query_state_group_is_case_insensitive_and_trims() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("  OPEN , Completed ".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, None).unwrap(),
            "?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest%2Ccompleted"
        );
    }

    #[test]
    fn build_list_query_all_with_other_tokens_still_omits() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("all,completed".into()),
            ..Default::default()
        };
        assert_eq!(build_list_query(&args, None).unwrap(), "");
    }

    #[test]
    fn build_list_query_unknown_state_group_is_invalid() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("bogus".into()),
            ..Default::default()
        };
        let err = build_list_query(&args, None).unwrap_err();
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("bogus"));
    }

    #[test]
    fn visible_state_group_default_is_open() {
        let args = ListArgs {
            project: "ENG".into(),
            ..Default::default()
        };
        assert_eq!(visible_state_group(&args).as_deref(), Some("open"));
    }

    #[test]
    fn visible_state_group_explicit_alias() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("closed".into()),
            ..Default::default()
        };
        assert_eq!(visible_state_group(&args).as_deref(), Some("closed"));
    }

    #[test]
    fn visible_state_group_all_is_all() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("all".into()),
            ..Default::default()
        };
        assert_eq!(visible_state_group(&args).as_deref(), Some("all"));
    }

    #[test]
    fn visible_state_group_explicit_state_is_none() {
        let args = ListArgs {
            project: "ENG".into(),
            state: Some("Backlog".into()),
            ..Default::default()
        };
        assert_eq!(visible_state_group(&args), None);
    }

    #[test]
    fn build_list_query_maps_every_filter_flag() {
        let args = ListArgs {
            project: "ENG".into(),
            state: Some("Backlog,In Review".into()),
            state_group: Some("backlog,started".into()),
            label: Some("bug".into()),
            priority: Some("high,urgent".into()),
            fields: Some("id,name".into()),
            ..Default::default()
        };
        assert_eq!(
            build_list_query(&args, Some("null".into())).unwrap(),
            "?state=Backlog%2CIn%20Review&state_group=backlog%2Cstarted&labels=bug\
             &priority=high%2Curgent&fields=id%2Cname&parent=null"
        );
    }

    #[test]
    fn build_list_query_rejects_blank_filter_values() {
        let args = ListArgs {
            project: "ENG".into(),
            state_group: Some("  ".into()),
            ..Default::default()
        };
        let err = build_list_query(&args, None).unwrap_err();
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("--state-group"));
    }

    #[test]
    fn null_parent_accepts_none_and_null() {
        assert!(is_null_parent("none"));
        assert!(is_null_parent(" NULL "));
        assert!(!is_null_parent("ENG-1"));
    }

    fn search_args(query: &str) -> SearchArgs {
        SearchArgs {
            query: query.to_string(),
            project: None,
            status: "all".to_string(),
            state_group: None,
            since: None,
            limit: None,
            sort: None,
        }
    }

    #[test]
    fn build_search_params_rejects_empty_query() {
        let args = search_args("");
        let err = build_search_params(&args).expect_err("empty query must be invalid");
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("search query"));
    }

    #[test]
    fn build_search_params_rejects_whitespace_query() {
        let args = search_args("   ");
        assert!(build_search_params(&args).is_err());
    }

    #[test]
    fn build_search_params_minimum_only_carries_q() {
        let args = search_args("hello world");
        let params = build_search_params(&args).expect("valid args");
        // Common-path URLs stay terse — `status=all` is the server
        // default and is intentionally omitted.
        assert_eq!(params, vec![("q", "hello world".to_string())]);
    }

    #[test]
    fn build_search_params_carries_all_flags_in_documented_order() {
        // Order matters: the URL contract is documented (q first, then
        // project, status, since, limit, sort) and tests should pin it
        // so a future re-shuffle here is caught before it lands.
        let args = SearchArgs {
            query: "cache".to_string(),
            project: Some("ENG".to_string()),
            status: "closed".to_string(),
            state_group: None,
            since: Some("2025-01-01T00:00:00Z".to_string()),
            limit: Some(5),
            sort: Some("-created".to_string()),
        };
        let params = build_search_params(&args).expect("valid args");
        assert_eq!(
            params,
            vec![
                ("q", "cache".to_string()),
                ("project", "ENG".to_string()),
                ("status", "closed".to_string()),
                ("since", "2025-01-01T00:00:00Z".to_string()),
                ("limit", "5".to_string()),
                ("sort", "-created".to_string()),
            ]
        );
    }

    #[test]
    fn build_search_params_url_targets_advanced_endpoint() {
        // End-to-end string check: the resulting query string lands on
        // the documented advanced-search path with the documented param
        // names. Catches any future rename of `q` → `query` etc. that
        // would silently break the prompt-fragment contract.
        let args = SearchArgs {
            query: "x".to_string(),
            project: None,
            status: "open".to_string(),
            state_group: None,
            since: None,
            limit: Some(10),
            sort: None,
        };
        let params = build_search_params(&args).expect("valid args");
        let query_string = build_query_string(&params);
        assert_eq!(query_string, "?q=x&status=open&limit=10");
    }

    #[test]
    fn build_search_params_state_group_alias() {
        let args = SearchArgs {
            query: "x".to_string(),
            project: None,
            status: "all".to_string(),
            state_group: Some("closed".to_string()),
            since: None,
            limit: None,
            sort: None,
        };
        let params = build_search_params(&args).expect("valid");
        assert_eq!(
            params,
            vec![("q", "x".to_string()), ("status", "closed".to_string())]
        );
    }

    #[test]
    fn build_search_params_state_group_all_omits_status() {
        let args = SearchArgs {
            query: "x".to_string(),
            project: None,
            status: "open".to_string(),
            state_group: Some("all".to_string()),
            since: None,
            limit: None,
            sort: None,
        };
        let params = build_search_params(&args).expect("valid");
        assert_eq!(params, vec![("q", "x".to_string())]);
    }

    #[test]
    fn build_search_params_unknown_state_group_is_invalid() {
        let args = SearchArgs {
            query: "x".to_string(),
            project: None,
            status: "all".to_string(),
            state_group: Some("bogus".to_string()),
            since: None,
            limit: None,
            sort: None,
        };
        assert!(build_search_params(&args).is_err());
    }

    #[test]
    fn build_search_params_omits_empty_project() {
        // `--project ""` (or trailing whitespace) must not survive into
        // the URL — the server treats missing project as workspace-wide
        // and an empty-string param would 400.
        let args = SearchArgs {
            query: "x".to_string(),
            project: Some("   ".to_string()),
            status: "all".to_string(),
            state_group: None,
            since: None,
            limit: None,
            sort: None,
        };
        let params = build_search_params(&args).expect("valid args");
        assert!(params.iter().all(|(k, _)| *k != "project"));
    }

    // --- parent support --------------------------------------------------

    #[test]
    fn build_create_body_includes_resolved_parent() {
        let body = build_create_body(
            "Sub-task".to_string(),
            None,
            None,
            None,
            Some("11111111-2222-3333-4444-555555555555".to_string()),
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            body.get("parent").and_then(Value::as_str),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(body.get("name").and_then(Value::as_str), Some("Sub-task"));
    }

    #[test]
    fn build_create_body_omits_parent_when_absent() {
        let body = build_create_body(
            "Top-level".to_string(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!body.contains_key("parent"));
    }

    #[test]
    fn build_patch_body_sets_parent_uuid() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Set("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string()),
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("parent is a valid mutation");
        assert_eq!(
            body.get("parent").and_then(Value::as_str),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
    }

    #[test]
    fn build_patch_body_clear_parent_sends_null() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Clear,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("clear-parent is a valid mutation");
        // `--clear-parent` must emit an explicit JSON null (detach), not omit
        // the key — omitting it would leave the parent unchanged server-side.
        assert_eq!(body.get("parent"), Some(&Value::Null));
    }

    #[test]
    fn build_patch_body_parent_alone_satisfies_guard() {
        // A parent mutation with no other flag must not trip the
        // "at least one of ..." guard.
        assert!(
            build_patch_body(
                None,
                None,
                None,
                None,
                ParentPatch::Set("x".to_string()),
                None,
                None,
                ExecutionTargetPatch {
                    pod: None,
                    runner: RunnerPatch::Unchanged
                },
                WorkTypePatch::Unchanged,
                None,
            )
            .is_ok()
        );
        assert!(
            build_patch_body(
                None,
                None,
                None,
                None,
                ParentPatch::Clear,
                None,
                None,
                ExecutionTargetPatch {
                    pod: None,
                    runner: RunnerPatch::Unchanged
                },
                WorkTypePatch::Unchanged,
                None,
            )
            .is_ok()
        );
    }

    #[test]
    fn build_patch_body_empty_is_rejected() {
        let err = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect_err("no mutations must be rejected");
        assert_eq!(err.exit_code, EXIT_INVALID);
        // The guard message advertises the parent flags so agents can discover them.
        assert!(err.message.contains("--parent"));
        assert!(err.message.contains("--clear-parent"));
    }

    /// Parse `pidash issue patch` args in isolation. `PatchArgs` derives
    /// `Args`, not `Parser`, so wrap it in a throwaway `Parser` to exercise the
    /// `conflicts_with` relationship the way clap enforces it at runtime.
    #[derive(Debug, clap::Parser)]
    struct PatchArgsHarness {
        #[command(flatten)]
        args: PatchArgs,
    }

    #[test]
    fn patch_parent_and_clear_parent_conflict() {
        use clap::Parser;
        let err = PatchArgsHarness::try_parse_from([
            "patch",
            "PROJ-1",
            "--parent",
            "PROJ-2",
            "--clear-parent",
        ])
        .expect_err("--parent and --clear-parent are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn patch_parent_alone_parses() {
        use clap::Parser;
        let parsed =
            PatchArgsHarness::try_parse_from(["patch", "PROJ-1", "--parent", "PROJ-2"]).unwrap();
        assert_eq!(parsed.args.parent.as_deref(), Some("PROJ-2"));
        assert!(!parsed.args.clear_parent);
    }

    #[test]
    fn patch_clear_parent_alone_parses() {
        use clap::Parser;
        let parsed =
            PatchArgsHarness::try_parse_from(["patch", "PROJ-1", "--clear-parent"]).unwrap();
        assert!(parsed.args.clear_parent);
        assert!(parsed.args.parent.is_none());
    }

    #[test]
    fn patch_work_type_and_clear_work_type_conflict() {
        use clap::Parser;
        let err = PatchArgsHarness::try_parse_from([
            "patch",
            "PROJ-1",
            "--work-type",
            "general",
            "--clear-work-type",
        ])
        .expect_err("--work-type and --clear-work-type are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn patch_work_type_alone_parses() {
        use clap::Parser;
        let parsed =
            PatchArgsHarness::try_parse_from(["patch", "PROJ-1", "--work-type", "software"])
                .unwrap();
        assert_eq!(parsed.args.work_type.as_deref(), Some("software"));
        assert!(!parsed.args.clear_work_type);
    }

    #[test]
    fn build_patch_body_sets_work_type() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Set("general".to_string()),
            None,
        )
        .expect("work type alone is a valid mutation");
        assert_eq!(
            body.get("work_type").and_then(Value::as_str),
            Some("general")
        );
    }

    #[test]
    fn build_patch_body_clear_work_type_sends_null() {
        // `--clear-work-type` must emit an explicit JSON null (inherit the
        // project default), not omit the key — omitting it would leave the
        // work type unchanged server-side.
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Clear,
            None,
        )
        .expect("clear-work-type is a valid mutation");
        assert_eq!(body.get("work_type"), Some(&Value::Null));
    }

    #[test]
    fn build_patch_body_guard_advertises_the_work_type_flags() {
        let err = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect_err("no mutations must be rejected");
        assert!(err.message.contains("--work-type"));
        assert!(err.message.contains("--clear-work-type"));
    }

    #[derive(Debug, clap::Parser)]
    struct TestCli {
        #[command(flatten)]
        issue: IssueArgs,
    }

    #[test]
    fn tree_parses_identifier_and_flags() {
        let parsed = TestCli::try_parse_from(["pidash", "tree", "ENG-42"]).expect("parse tree");
        match parsed.issue.command {
            IssueCommand::Tree(a) => {
                assert_eq!(a.identifier, "ENG-42");
                assert!(!a.recursive && !a.open);
            }
            other => panic!("expected tree, got {other:?}"),
        }
        let parsed = TestCli::try_parse_from(["pidash", "tree", "ENG-42", "--recursive", "--open"])
            .expect("parse tree --recursive --open");
        match parsed.issue.command {
            IssueCommand::Tree(a) => assert!(a.recursive && a.open),
            other => panic!("expected tree, got {other:?}"),
        }
    }

    #[test]
    fn tree_path_adds_recursive_only_when_asked() {
        assert_eq!(
            tree_path("acme", "p1", "i1", false),
            "workspaces/acme/projects/p1/work-items/i1/tree/"
        );
        assert_eq!(
            tree_path("acme", "p1", "i1", true),
            "workspaces/acme/projects/p1/work-items/i1/tree/?recursive=true"
        );
    }

    #[test]
    fn keep_open_children_drops_completed_and_cancelled_only() {
        let mut resp = json!({
            "rollup": {"total": 4, "done": 2, "open": 2},
            "children": [
                {"identifier": "ENG-1", "state_group": "completed"},
                {"identifier": "ENG-2", "state_group": "started"},
                {"identifier": "ENG-3", "state_group": "cancelled"},
                {"identifier": "ENG-4", "state_group": null},
            ],
        });
        keep_open_children(&mut resp);
        let left: Vec<&str> = resp["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["identifier"].as_str().unwrap())
            .collect();
        assert_eq!(left, ["ENG-2", "ENG-4"]);
        assert_eq!(resp["rollup"]["total"], 4);
    }

    #[test]
    fn run_ai_parses_positional_identifier() {
        let parsed = TestCli::try_parse_from(["pidash", "run-ai", "ENG-42"]).expect("parse run-ai");
        match parsed.issue.command {
            IssueCommand::RunAi(a) => {
                assert_eq!(a.identifier, "ENG-42");
                assert!(!a.pod_once);
            }
            other => panic!("expected run-ai, got {other:?}"),
        }
    }

    #[test]
    fn run_ai_pod_once_parses() {
        let parsed = TestCli::try_parse_from(["pidash", "run-ai", "ENG-42", "--pod-once"])
            .expect("parse run-ai --pod-once");
        match parsed.issue.command {
            IssueCommand::RunAi(a) => assert!(a.pod_once),
            other => panic!("expected run-ai, got {other:?}"),
        }
    }

    #[test]
    fn run_ai_requires_an_identifier() {
        // A missing positional identifier is a clap parse error, not a
        // silent workspace-wide call.
        assert!(TestCli::try_parse_from(["pidash", "run-ai"]).is_err());
    }

    #[test]
    fn run_ai_path_targets_the_work_item_run_ai_route() {
        assert_eq!(
            run_ai_path(
                "eng",
                "11111111-1111-1111-1111-111111111111",
                "22222222-2222-2222-2222-222222222222"
            ),
            "workspaces/eng/projects/11111111-1111-1111-1111-111111111111/work-items/22222222-2222-2222-2222-222222222222/run-ai/"
        );
    }

    #[test]
    fn wait_requires_an_identifier() {
        // A missing positional identifier is a clap parse error, not a
        // silent workspace-wide call.
        assert!(TestCli::try_parse_from(["pidash", "wait"]).is_err());
    }

    #[test]
    fn wait_parses_an_identifier() {
        let parsed = TestCli::try_parse_from(["pidash", "wait", "ENG-42"])
            .expect("wait accepts a project-scoped identifier");
        match parsed.issue.command {
            IssueCommand::Wait { identifier } => assert_eq!(identifier, "ENG-42"),
            other => panic!("expected wait, got {other:?}"),
        }
    }

    #[test]
    fn wait_path_targets_the_work_item_wait_route() {
        assert_eq!(
            wait_path(
                "eng",
                "11111111-1111-1111-1111-111111111111",
                "22222222-2222-2222-2222-222222222222"
            ),
            "workspaces/eng/projects/11111111-1111-1111-1111-111111111111/work-items/22222222-2222-2222-2222-222222222222/wait/"
        );
    }

    fn relate_args(argv: &[&str]) -> Result<RelateArgs, clap::Error> {
        let mut full = vec!["pidash", "relate"];
        full.extend_from_slice(argv);
        TestCli::try_parse_from(full).map(|parsed| match parsed.issue.command {
            IssueCommand::Relate(a) => a,
            other => panic!("expected relate, got {other:?}"),
        })
    }

    #[test]
    fn relate_splits_comma_separated_targets() {
        let args = relate_args(&["ENG-7", "--blocked-by", "ENG-3,ENG-4"]).expect("parse relate");
        assert_eq!(args.identifier, "ENG-7");
        let (relation_type, refs) = args.relation().unwrap();
        assert_eq!(relation_type, "blocked_by");
        assert_eq!(refs, vec!["ENG-3".to_string(), "ENG-4".to_string()]);
    }

    #[test]
    fn relate_drops_blank_entries() {
        let args = relate_args(&["ENG-7", "--relates-to", " ENG-3 ,,ENG-4"]).unwrap();
        let (relation_type, refs) = args.relation().unwrap();
        assert_eq!(relation_type, "relates_to");
        assert_eq!(refs, vec!["ENG-3".to_string(), "ENG-4".to_string()]);

        let args = relate_args(&["ENG-7", "--blocking", ","]).unwrap();
        let err = args.relation().expect_err("no targets left");
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("--blocking"));
    }

    #[test]
    fn relate_takes_exactly_one_relation_flag() {
        let err = relate_args(&["ENG-7"]).expect_err("a relation flag is required");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
        let err = relate_args(&["ENG-7", "--blocked-by", "ENG-3", "--blocking", "ENG-4"])
            .expect_err("relation flags are exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn unrelate_and_relations_parse() {
        let parsed =
            TestCli::try_parse_from(["pidash", "unrelate", "ENG-7", "--blocked-by", "ENG-3"])
                .unwrap();
        match parsed.issue.command {
            IssueCommand::Unrelate(a) => assert_eq!(a.relation().unwrap().0, "blocked_by"),
            other => panic!("expected unrelate, got {other:?}"),
        }
        let parsed = TestCli::try_parse_from(["pidash", "relations", "ENG-7"]).unwrap();
        match parsed.issue.command {
            IssueCommand::Relations { identifier } => assert_eq!(identifier, "ENG-7"),
            other => panic!("expected relations, got {other:?}"),
        }
    }
    // --- label support ---------------------------------------------------

    #[test]
    fn build_create_body_sends_resolved_label_uuids() {
        let body = build_create_body(
            "Crash on save".to_string(),
            None,
            None,
            None,
            None,
            Some(vec!["l-bug".to_string(), "l-fe".to_string()]),
            None,
            None,
            None,
        );
        assert_eq!(body.get("labels"), Some(&json!(["l-bug", "l-fe"])));
    }

    #[test]
    fn build_create_body_omits_labels_when_absent() {
        let body = build_create_body(
            "T".to_string(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!body.contains_key("labels"));
    }

    #[test]
    fn build_patch_body_replaces_the_whole_label_set() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            Some(vec!["l-bug".to_string()]),
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("labels alone is a valid mutation");
        assert_eq!(body.get("labels"), Some(&json!(["l-bug"])));
    }

    #[test]
    fn build_patch_body_clear_labels_sends_an_empty_array() {
        // `--clear-labels` must emit `[]` (detach all), not omit the key —
        // omitting it would leave the labels untouched server-side.
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            Some(vec![]),
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("clear-labels is a valid mutation");
        assert_eq!(body.get("labels"), Some(&json!([])));
    }

    // --- dedicated runner (§14.5) ----------------------------------------

    #[test]
    fn build_create_body_sends_assigned_pod_and_runner() {
        let body = build_create_body(
            "T".to_string(),
            None,
            None,
            None,
            None,
            None,
            Some("pod-uuid".to_string()),
            Some("runner-uuid".to_string()),
            None,
        );
        assert_eq!(
            body.get("assigned_pod").and_then(Value::as_str),
            Some("pod-uuid")
        );
        assert_eq!(
            body.get("assigned_runner").and_then(Value::as_str),
            Some("runner-uuid")
        );
    }

    #[test]
    fn build_create_body_omits_assignment_when_absent() {
        let body = build_create_body(
            "T".to_string(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!body.contains_key("assigned_pod"));
        assert!(!body.contains_key("assigned_runner"));
    }

    #[test]
    fn build_patch_body_runner_alone_satisfies_guard_and_sends_uuid() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Set("runner-uuid".to_string()),
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("runner alone is a valid mutation");
        assert_eq!(
            body.get("assigned_runner").and_then(Value::as_str),
            Some("runner-uuid")
        );
        assert!(!body.contains_key("assigned_pod"));
    }

    #[test]
    fn build_patch_body_clear_runner_sends_explicit_null() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Clear,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("clear-runner alone is a valid mutation");
        assert_eq!(body.get("assigned_runner"), Some(&Value::Null));
    }

    #[test]
    fn build_patch_body_pod_without_runner_clears_runner() {
        // Design §13.1: `--pod` alone returns the issue to "any runner in
        // the pod".
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: Some("pod-uuid".to_string()),
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("pod alone is a valid mutation");
        assert_eq!(
            body.get("assigned_pod").and_then(Value::as_str),
            Some("pod-uuid")
        );
        assert_eq!(body.get("assigned_runner"), Some(&Value::Null));
    }

    #[test]
    fn build_patch_body_pod_and_runner_sends_both() {
        let body = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: Some("pod-uuid".to_string()),
                runner: RunnerPatch::Set("runner-uuid".to_string()),
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("pod+runner is a valid mutation");
        assert_eq!(
            body.get("assigned_pod").and_then(Value::as_str),
            Some("pod-uuid")
        );
        assert_eq!(
            body.get("assigned_runner").and_then(Value::as_str),
            Some("runner-uuid")
        );
    }

    #[test]
    fn build_patch_body_untouched_assignment_is_omitted() {
        let body = build_patch_body(
            Some("New title"),
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect("title alone is a valid mutation");
        assert!(!body.contains_key("assigned_pod"));
        assert!(!body.contains_key("assigned_runner"));
    }

    #[test]
    fn run_ai_body_pod_once_sends_pin_only_when_asked() {
        assert_eq!(run_ai_body(true), json!({ "pin": "pod_once" }));
        assert_eq!(run_ai_body(false), json!({}));
    }

    #[test]
    fn match_runner_resolves_exact_name_case_insensitively() {
        let rows = vec![
            ProjectRunner {
                id: "r1".to_string(),
                name: "gpu-box".to_string(),
            },
            ProjectRunner {
                id: "r2".to_string(),
                name: "cpu-box".to_string(),
            },
        ];
        assert_eq!(match_runner(&rows, "GPU-BOX").unwrap(), "r1");
        assert_eq!(match_runner(&rows, " cpu-box ").unwrap(), "r2");
    }

    #[test]
    fn match_runner_not_found_lists_available() {
        let rows = vec![ProjectRunner {
            id: "r1".to_string(),
            name: "gpu-box".to_string(),
        }];
        let err = match_runner(&rows, "nope").expect_err("unknown runner must fail");
        assert_eq!(err.exit_code, crate::api_client::EXIT_NOT_FOUND);
        assert!(err.message.contains("not found"), "{}", err.message);
    }

    #[test]
    fn match_runner_ambiguous_lists_matches() {
        let rows = vec![
            ProjectRunner {
                id: "r1".to_string(),
                name: "box".to_string(),
            },
            ProjectRunner {
                id: "r2".to_string(),
                name: "BOX".to_string(),
            },
        ];
        let err = match_runner(&rows, "box").expect_err("ambiguous runner must fail");
        assert!(err.message.contains("matched 2 runners"), "{}", err.message);
    }

    #[test]
    fn match_pod_accepts_full_and_bare_names() {
        let rows = vec![
            ProjectPod {
                id: "p1".to_string(),
                name: "ENG_default".to_string(),
            },
            ProjectPod {
                id: "p2".to_string(),
                name: "ENG_gpu".to_string(),
            },
        ];
        assert_eq!(match_pod(&rows, "ENG_gpu").unwrap(), "p2");
        assert_eq!(match_pod(&rows, "default").unwrap(), "p1");
    }

    #[test]
    fn match_pod_bare_name_ambiguity_lists_matches() {
        let rows = vec![
            ProjectPod {
                id: "p1".to_string(),
                name: "ENG_default".to_string(),
            },
            ProjectPod {
                id: "p2".to_string(),
                name: "X_default".to_string(),
            },
        ];
        let err = match_pod(&rows, "default").expect_err("ambiguous bare pod must fail");
        assert!(err.message.contains("matched 2 pods"), "{}", err.message);
    }

    #[test]
    fn runners_list_path_encodes_project_and_assignable_for() {
        assert_eq!(
            runners_list_path("eng", "pid-1", Some("iid-1")),
            "workspaces/eng/runners/?project=pid-1&assignable_for=iid-1"
        );
        assert_eq!(
            runners_list_path("eng", "pid-1", None),
            "workspaces/eng/runners/?project=pid-1"
        );
    }

    #[test]
    fn patch_runner_and_clear_runner_conflict() {
        use clap::Parser;
        let err = PatchArgsHarness::try_parse_from([
            "patch",
            "PROJ-1",
            "--runner",
            "gpu-box",
            "--clear-runner",
        ])
        .expect_err("--runner and --clear-runner are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_patch_body_guard_advertises_the_label_flags() {
        let err = build_patch_body(
            None,
            None,
            None,
            None,
            ParentPatch::Unchanged,
            None,
            None,
            ExecutionTargetPatch {
                pod: None,
                runner: RunnerPatch::Unchanged,
            },
            WorkTypePatch::Unchanged,
            None,
        )
        .expect_err("no mutations must be rejected");
        for flag in ["--label", "--add-label", "--remove-label", "--clear-labels"] {
            assert!(
                err.message.contains(flag),
                "{flag} missing from {}",
                err.message
            );
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn merge_labels_appends_additions_after_the_existing_order() {
        let out = merge_labels(&ids(&["a", "b"]), &ids(&["c"]), &[]).expect("merge");
        assert_eq!(out, ids(&["a", "b", "c"]));
    }

    #[test]
    fn merge_labels_is_idempotent_for_an_already_attached_label() {
        // Adding a label the issue carries is a no-op, not a duplicate row.
        let out = merge_labels(&ids(&["a", "b"]), &ids(&["b"]), &[]).expect("merge");
        assert_eq!(out, ids(&["a", "b"]));
    }

    #[test]
    fn merge_labels_drops_removals_and_ignores_unattached_ones() {
        let out = merge_labels(&ids(&["a", "b"]), &[], &ids(&["b", "zz"])).expect("merge");
        assert_eq!(out, ids(&["a"]));
    }

    #[test]
    fn merge_labels_refuses_a_label_in_both_flags() {
        let err = merge_labels(&ids(&["a"]), &ids(&["b"]), &ids(&["b"])).expect_err("conflict");
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert!(err.message.contains("--add-label"));
        assert!(err.message.contains("--remove-label"));
    }

    #[test]
    fn current_label_ids_reads_plain_uuid_strings() {
        let raw = json!({"id": "i-1", "labels": ["l-a", "l-b"]});
        assert_eq!(current_label_ids(&raw).unwrap(), ids(&["l-a", "l-b"]));
    }

    #[test]
    fn current_label_ids_reads_an_expanded_label_payload() {
        let raw = json!({"id": "i-1", "labels": [{"id": "l-a", "name": "bug"}]});
        assert_eq!(current_label_ids(&raw).unwrap(), ids(&["l-a"]));
    }

    #[test]
    fn current_label_ids_refuses_to_assume_an_empty_set() {
        // A payload without `labels` must not be read as "no labels": a
        // --remove-label merge would then strip every other label off the issue.
        let err = current_label_ids(&json!({"id": "i-1"})).expect_err("missing labels");
        assert_eq!(err.exit_code, EXIT_SERVER);
        assert!(err.message.contains("--add-label"));
    }

    #[test]
    fn patch_parses_every_label_flag() {
        let cli = crate::cli::Cli::try_parse_from([
            "pidash",
            "issue",
            "patch",
            "ENG-7",
            "--add-label",
            "bug",
            "--add-label",
            "a,b",
            "--remove-label",
            "stale",
        ])
        .expect("repeatable label flags should parse");
        let Some(crate::cli::Command::Issue(args)) = cli.command else {
            panic!("expected an issue command");
        };
        let IssueCommand::Patch(patch) = args.command else {
            panic!("expected patch");
        };
        assert_eq!(patch.add_label, ids(&["bug", "a,b"]));
        assert_eq!(patch.remove_label, ids(&["stale"]));
    }

    #[test]
    fn patch_rejects_label_combined_with_add_label() {
        // `--label` states the whole set; mixing it with a relative flag has
        // no single defensible meaning, so clap must reject it up front.
        crate::cli::Cli::try_parse_from([
            "pidash",
            "issue",
            "patch",
            "ENG-7",
            "--label",
            "bug",
            "--add-label",
            "chore",
        ])
        .expect_err("--label and --add-label must conflict");
    }

    #[test]
    fn patch_rejects_clear_labels_combined_with_add_label() {
        crate::cli::Cli::try_parse_from([
            "pidash",
            "issue",
            "patch",
            "ENG-7",
            "--clear-labels",
            "--add-label",
            "chore",
        ])
        .expect_err("--clear-labels and --add-label must conflict");
    }
}

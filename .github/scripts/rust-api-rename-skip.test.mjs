// Tests for rust-api-rename-skip.sh (PDASHOSS01-498): when may the rust-api
// quarantine skip a push to main because it landed rename PRs?
// Run: node --test .github/scripts/rust-api-rename-skip.test.mjs
// Needs git, bash and jq. `gh` is replaced by a stub that serves fixture JSON
// per API path and applies the script's real --jq filter with jq.
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync, chmodSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT =
  process.env.RENAME_SKIP_SCRIPT ?? join(dirname(fileURLToPath(import.meta.url)), "rust-api-rename-skip.sh");
const REPO = "owner/repo";

const GH_STUB = `#!/usr/bin/env bash
# gh api <path> --jq <filter>: serve $FIXTURES/<path with / and ? replaced>.json
[ "$1" = "api" ] || exit 2
path="$2"; shift 2
filter=.
while [ $# -gt 0 ]; do case "$1" in --jq) filter="$2"; shift 2 ;; *) shift ;; esac; done
file="$FIXTURES/$(printf '%s' "$path" | tr '/?&=%' '_____').json"
[ -f "$file" ] || { echo "gh: HTTP 404 $path" >&2; exit 1; }
jq -r "$filter" "$file"
`;

function git(cwd, ...args) {
  return execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
}

/** A repo with a base commit and `n` pushed commits; returns their SHAs. */
function setup(n) {
  const dir = mkdtempSync(join(tmpdir(), "rename-skip-"));
  const repo = join(dir, "repo");
  const fixtures = join(dir, "fixtures");
  const bin = join(dir, "bin");
  for (const d of [repo, fixtures, bin]) execFileSync("mkdir", ["-p", d]);
  writeFileSync(join(bin, "gh"), GH_STUB);
  chmodSync(join(bin, "gh"), 0o755);
  git(repo, "init", "-q");
  git(repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base");
  const base = git(repo, "rev-parse", "HEAD");
  const commits = [];
  for (let i = 0; i < n; i++) {
    git(repo, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", `c${i}`);
    commits.push(git(repo, "rev-parse", "HEAD"));
  }
  const fixture = (path, body) =>
    writeFileSync(join(fixtures, `${path.replace(/[/?&=%]/g, "_")}.json`), JSON.stringify(body));
  const run = (before = base, after = commits.at(-1) ?? base) =>
    spawnSync("bash", [SCRIPT, before, after, REPO], {
      cwd: repo,
      encoding: "utf8",
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, FIXTURES: fixtures },
    });
  return { dir, base, commits, fixture, run };
}

const pulls = (sha) => `repos/${REPO}/commits/${sha}/pulls`;
const guardRuns = (head) =>
  `repos/${REPO}/actions/workflows/rename-guard.yml/runs?head_sha=${head}&event=pull_request&per_page=100`;
const guardJobs = (id) => `repos/${REPO}/actions/runs/${id}/jobs`;
const pr = (number, head, labels = ["rename"], mergedAt = "2026-12-16T05:40:04Z", base = "main") => ({
  number,
  merged_at: mergedAt,
  head: { sha: head },
  base: { ref: base },
  labels: labels === null ? null : labels.map((name) => ({ name })),
});
/** A Rename guard workflow run titled by rename-guard.yml's run-name. */
const guardRun = (
  id,
  number,
  head,
  { base = "main", runNumber = id, path = ".github/workflows/rename-guard.yml" } = {}
) => ({
  id,
  run_number: runNumber,
  event: "pull_request",
  path,
  head_sha: head,
  display_title: `Rename guard: PR #${number} into ${base}`,
});
const jobs = (...conclusions) => ({
  total_count: conclusions.length,
  jobs: conclusions.map((conclusion) => ({
    name: "Rename guard",
    status: conclusion === null ? "in_progress" : "completed",
    conclusion,
  })),
});
/** Serve the guard runs for `head` and each run's jobs: [[run, conclusion], ...]. */
function guards(fixture, head, ...entries) {
  fixture(guardRuns(head), { total_count: entries.length, workflow_runs: entries.map(([run]) => run) });
  for (const [run, conclusion] of entries) fixture(guardJobs(run.id), jobs(conclusion));
}

function withRepo(n, fn) {
  const ctx = setup(n);
  try {
    fn(ctx);
  } finally {
    rmSync(ctx.dir, { recursive: true, force: true });
  }
}

test("skips a rename PR whose guard passed on its merged head", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1"), "success"]);
    const r = run();
    assert.equal(r.status, 0, r.stdout + r.stderr);
  }));

test("skips a multi-commit push when every commit maps to the same passing rename PR", () =>
  withRepo(3, ({ commits, fixture, run }) => {
    for (const c of commits) fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1"), "success"]);
    assert.equal(run().status, 0);
  }));

test("does not skip a labelled PR whose guard never ran (label added after merge)", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1");
    const r = run();
    assert.notEqual(r.status, 0);
    assert.match(r.stdout, /no passing Rename guard/);
  }));

test("does not skip when the latest guard was skipped, failed or is still running", () => {
  for (const conclusion of ["skipped", "failure", "cancelled", null]) {
    withRepo(1, ({ commits: [c], fixture, run }) => {
      fixture(pulls(c), [pr(3724, "h1")]);
      guards(fixture, "h1", [guardRun(1, 3724, "h1"), conclusion]);
      assert.notEqual(run().status, 0, `conclusion ${conclusion}`);
    });
  }
});

test("judges the PR's latest guard run, not an older passing one", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1", [guardRun(7, 3724, "h1"), "skipped"], [guardRun(5, 3724, "h1"), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("does not accept another PR's passing guard on the same head (stacked PR)", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    // #3801 (into a feature branch) and #3802 (into main) share head h1. Only
    // #3801's guard ran and passed; #3802 merged into main.
    fixture(pulls(c), [pr(3802, "h1")]);
    guards(fixture, "h1", [guardRun(1, 3801, "h1", { base: "feature" }), "success"]);
    // The commit's check runs show that passing job with no tie to a PR; the
    // pre-fix script trusted this view and skipped.
    fixture(`repos/${REPO}/commits/h1/check-runs?check_name=Rename%20guard&filter=latest`, {
      total_count: 1,
      check_runs: [
        { name: "Rename guard", status: "completed", conclusion: "success", app: { slug: "github-actions" } },
      ],
    });
    const r = run();
    assert.notEqual(r.status, 0);
    assert.match(r.stdout, /no passing Rename guard/);
  }));

test("does not accept a guard that ran while the PR targeted another base", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    // The guard passed against `feature`; the PR was then retargeted to main.
    fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1", { base: "feature" }), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("ignores a passing run from a workflow other than rename-guard.yml", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1", { path: ".github/workflows/spoof.yml" }), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("does not skip a passing guard once the rename label is gone", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1", [])]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1"), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("fails closed when the PR payload has no labels array", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1", null)]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1"), "success"]);
    const r = run();
    assert.notEqual(r.status, 0);
    assert.match(r.stdout, /not labelled rename/);
  }));

test("does not skip when any pushed commit comes from an unlabelled PR", () =>
  withRepo(2, ({ commits: [a, b], fixture, run }) => {
    fixture(pulls(a), [pr(3722, "h0", ["self-host"])]);
    fixture(pulls(b), [pr(3724, "h1")]);
    guards(fixture, "h0", [guardRun(1, 3722, "h0"), "success"]);
    guards(fixture, "h1", [guardRun(2, 3724, "h1"), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("does not skip a commit with no merged PR (direct push or open PR only)", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1", ["rename"], null)]);
    guards(fixture, "h1", [guardRun(1, 3724, "h1"), "success"]);
    assert.notEqual(run().status, 0);
  }));

test("fails closed on an API error", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    // no workflow-runs fixture: the stub answers 404
    assert.notEqual(run().status, 0);
    fixture(guardRuns("h1"), { total_count: 1, workflow_runs: [guardRun(1, 3724, "h1")] });
    // runs found, but no jobs fixture: 404 again
    assert.notEqual(run().status, 0);
  }));

test("fails closed on an empty or unknown range", () =>
  withRepo(1, ({ base, run }) => {
    assert.notEqual(run(base, base).status, 0);
    assert.notEqual(run("0000000000000000000000000000000000000000", base).status, 0);
  }));

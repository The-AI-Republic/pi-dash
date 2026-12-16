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
const guard = (head) => `repos/${REPO}/commits/${head}/check-runs?check_name=Rename%20guard&filter=latest`;
const pr = (number, head, labels = ["rename"], mergedAt = "2026-12-16T05:40:04Z") => ({
  number,
  merged_at: mergedAt,
  head: { sha: head },
  labels: labels.map((name) => ({ name })),
});
const runs = (...conclusions) => ({
  total_count: conclusions.length,
  check_runs: conclusions.map((conclusion) => ({
    name: "Rename guard",
    status: conclusion === null ? "in_progress" : "completed",
    conclusion,
    app: { slug: "github-actions" },
  })),
});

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
    fixture(guard("h1"), runs("success"));
    const r = run();
    assert.equal(r.status, 0, r.stdout + r.stderr);
  }));

test("skips a multi-commit push when every commit maps to the same passing rename PR", () =>
  withRepo(3, ({ commits, fixture, run }) => {
    for (const c of commits) fixture(pulls(c), [pr(3724, "h1")]);
    fixture(guard("h1"), runs("success"));
    assert.equal(run().status, 0);
  }));

test("does not skip a labelled PR whose guard never ran (label added after merge)", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    fixture(guard("h1"), runs());
    const r = run();
    assert.notEqual(r.status, 0);
    assert.match(r.stdout, /no passing Rename guard/);
  }));

test("does not skip when the latest guard was skipped, failed or is still running", () => {
  for (const conclusion of ["skipped", "failure", "cancelled", null]) {
    withRepo(1, ({ commits: [c], fixture, run }) => {
      fixture(pulls(c), [pr(3724, "h1")]);
      fixture(guard("h1"), runs(conclusion));
      assert.notEqual(run().status, 0, `conclusion ${conclusion}`);
    });
  }
});

test("ignores a Rename guard check run reported by another app", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    const spoof = runs("success");
    spoof.check_runs[0].app.slug = "some-other-app";
    fixture(guard("h1"), spoof);
    assert.notEqual(run().status, 0);
  }));

test("does not skip a passing guard once the rename label is gone", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1", [])]);
    fixture(guard("h1"), runs("success"));
    assert.notEqual(run().status, 0);
  }));

test("does not skip when any pushed commit comes from an unlabelled PR", () =>
  withRepo(2, ({ commits: [a, b], fixture, run }) => {
    fixture(pulls(a), [pr(3722, "h0", ["self-host"])]);
    fixture(pulls(b), [pr(3724, "h1")]);
    fixture(guard("h0"), runs("success"));
    fixture(guard("h1"), runs("success"));
    assert.notEqual(run().status, 0);
  }));

test("does not skip a commit with no merged PR (direct push or open PR only)", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1", ["rename"], null)]);
    fixture(guard("h1"), runs("success"));
    assert.notEqual(run().status, 0);
  }));

test("fails closed on an API error", () =>
  withRepo(1, ({ commits: [c], fixture, run }) => {
    fixture(pulls(c), [pr(3724, "h1")]);
    // no check-runs fixture: the stub answers 404
    assert.notEqual(run().status, 0);
  }));

test("fails closed on an empty or unknown range", () =>
  withRepo(1, ({ base, run }) => {
    assert.notEqual(run(base, base).status, 0);
    assert.notEqual(run("0000000000000000000000000000000000000000", base).status, 0);
  }));

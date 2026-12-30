// Draft PR guard. Official CI runs only once a pull request is ready: a push
// to a draft must not spend runner time. For every workflow triggered by
// pull_request or pull_request_target this checks that
//   1. the trigger lists `ready_for_review` in its types, so marking a PR
//      ready starts the run (the default types do not include it);
//   2. every job skips drafts, either through the guard below as the first
//      conjunct of its own `if:`, or by needing a job that does. A job whose
//      `if:` calls always(), failure(), cancelled() or success() runs even
//      when its needs were skipped, so it must carry the guard itself or
//      have `needs.<gated job>.result == 'success'` as a top-level
//      conjunct (the release publisher, whose if: may not contain `||`);
//   3. the workflow has a concurrency group, so a new push cancels the old
//      run.
// The guard starts with `github.event_name != 'pull_request' ||`, so push,
// schedule, workflow_dispatch and merge_group runs are unchanged.
// A workflow started by workflow_run from a PR workflow cannot see the
// draft flag, so each of its jobs must skip PR-originated runs with
// `github.event.workflow_run.event != 'pull_request'`.
// Needs the pinned `yaml` package: npm ci --prefix .github/scripts
// Exits 1 and lists every problem.
import { readdirSync, readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "yaml";

export const DRAFT_GUARD = "github.event_name != 'pull_request' || github.event.pull_request.draft == false";
export const WORKFLOW_RUN_GUARD = "github.event.workflow_run.event != 'pull_request'";
const PR_EVENTS = ["pull_request", "pull_request_target"];
const STATUS_FN = /\b(always|failure|cancelled|success)\s*\(\s*\)/;

/** `${{ x }}` -> `x`, whitespace collapsed. */
const expr = (v) =>
  String(v ?? "")
    .trim()
    .replace(/^\$\{\{([\s\S]*)\}\}$/, "$1")
    .replace(/\s+/g, " ")
    .trim();

/** True when `cond` is the guard or starts with `(guard) &&`. */
export function startsWithGuard(cond, guard = DRAFT_GUARD) {
  const c = expr(cond);
  return c === guard || c === `(${guard})` || c.startsWith(`(${guard}) &&`);
}

function triggers(wf) {
  const on = wf?.on;
  if (typeof on === "string") return { [on]: null };
  if (Array.isArray(on)) return Object.fromEntries(on.map((e) => [e, null]));
  return on && typeof on === "object" ? on : {};
}

const asList = (v) => (v == null ? [] : Array.isArray(v) ? v : [v]);

/** Split `a && (b || c) && d` into its top-level conjuncts; null if a top-level `||` exists. */
export function conjuncts(cond) {
  const c = expr(cond);
  const parts = [];
  let depth = 0;
  let quote = false;
  let start = 0;
  for (let i = 0; i < c.length; i++) {
    const ch = c[i];
    if (ch === "'") quote = !quote;
    if (quote) continue;
    if (ch === "(") depth++;
    else if (ch === ")") depth--;
    else if (depth === 0 && c.startsWith("||", i)) return null;
    else if (depth === 0 && c.startsWith("&&", i)) {
      parts.push(c.slice(start, i).trim());
      start = i + 2;
      i++;
    }
  }
  parts.push(c.slice(start).trim());
  return parts.filter(Boolean);
}

/** Jobs that skip a run unless `guard` holds, following `needs`. */
function ungatedJobs(jobs, guard) {
  const memo = new Map();
  const gated = (name, seen = new Set()) => {
    if (memo.has(name)) return memo.get(name);
    if (seen.has(name)) return false;
    seen.add(name);
    const job = jobs[name] ?? {};
    let ok = startsWithGuard(job.if, guard);
    const needs = asList(job.needs).map(String);
    if (!ok && !STATUS_FN.test(expr(job.if))) ok = needs.some((n) => gated(n, seen));
    // `!cancelled() && needs.scan.result == 'success'` still skips when
    // `scan` was skipped, so requiring a gated need's success gates too.
    if (!ok)
      ok = (conjuncts(job.if) ?? []).some((part) => {
        const m = part.match(/^needs\.([\w-]+)\.result == 'success'$/);
        return m && needs.includes(m[1]) && gated(m[1], seen);
      });
    memo.set(name, ok);
    return ok;
  };
  return Object.keys(jobs).filter((j) => !gated(j));
}

/**
 * Return a list of problem strings for one workflow file's text.
 * `prWorkflowNames` is the set of `name:` values of PR-triggered workflows,
 * used to recognise workflow_run children.
 */
export function workflowProblems(text, prWorkflowNames = new Set()) {
  const wf = parse(text, { version: "1.2" });
  const on = triggers(wf);
  const jobs = wf?.jobs && typeof wf.jobs === "object" ? wf.jobs : {};
  const problems = [];
  const prEvents = PR_EVENTS.filter((e) => e in on);
  for (const event of prEvents) {
    const types = asList(on[event]?.types).map(String);
    if (!types.includes("ready_for_review"))
      problems.push(
        `on.${event}.types must list ready_for_review (got ${types.length ? types.join(", ") : "the default types"})`
      );
  }
  if (prEvents.length) {
    for (const job of ungatedJobs(jobs, DRAFT_GUARD))
      problems.push(`job "${job}" does not skip drafts: start its if: with (${DRAFT_GUARD}) or need a job that does`);
    if (!wf.concurrency) problems.push("a pull_request workflow needs a concurrency group keyed on the PR");
  }
  const wr = on.workflow_run;
  if (wr && asList(wr.workflows).some((w) => prWorkflowNames.has(String(w)))) {
    for (const job of ungatedJobs(jobs, WORKFLOW_RUN_GUARD))
      problems.push(`job "${job}" runs after a PR workflow: start its if: with (${WORKFLOW_RUN_GUARD})`);
  }
  return problems;
}

/** Scan every .yml/.yaml file in `dir`; return [{file, problem}]. */
export function checkDir(dir) {
  const files = readdirSync(dir)
    .filter((f) => /\.ya?ml$/.test(f))
    .toSorted();
  const texts = new Map(files.map((f) => [f, readFileSync(join(dir, f), "utf8")]));
  const prNames = new Set();
  for (const [f, t] of texts) {
    const wf = parse(t, { version: "1.2" });
    if (PR_EVENTS.some((e) => e in triggers(wf))) prNames.add(String(wf.name ?? f));
  }
  return files.flatMap((f) => workflowProblems(texts.get(f), prNames).map((problem) => ({ file: f, problem })));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const dir = process.argv[2] || join(dirname(fileURLToPath(import.meta.url)), "..", "workflows");
  const hits = checkDir(dir);
  for (const h of hits) console.error(`${join(dir, h.file)}: ${h.problem}`);
  if (hits.length) process.exit(1);
  console.log(`OK: every pull_request workflow in ${dir} waits for ready_for_review and skips drafts`);
}

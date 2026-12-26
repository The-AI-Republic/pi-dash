// Tests for check-workflow-drafts.mjs.
// Run: npm ci --prefix .github/scripts && node --test .github/scripts/check-workflow-drafts.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { parse } from "yaml";
import { DRAFT_GUARD, checkDir, conjuncts, startsWithGuard, workflowProblems } from "./check-workflow-drafts.mjs";

const WORKFLOWS = join(dirname(fileURLToPath(import.meta.url)), "..", "workflows");
const G = `\${{ ${DRAFT_GUARD} }}`;
const CONC =
  "concurrency:\n  group: x-${{ github.event.pull_request.number || github.ref }}\n  cancel-in-progress: true\n";
const TYPES = "    types: [opened, synchronize, reopened, ready_for_review]\n";

test("accepts a gated PR workflow", () => {
  const yml = `on:\n  pull_request:\n${TYPES}  push:\n${CONC}jobs:\n  a:\n    if: ${G}\n    runs-on: x\n  b:\n    needs: a\n    runs-on: x\n`;
  assert.deepEqual(workflowProblems(yml), []);
});

test("flags a PR trigger without ready_for_review, including the default types", () => {
  const job = `${CONC}jobs:\n  a:\n    if: ${G}\n`;
  assert.match(workflowProblems(`on:\n  pull_request:\n${job}`)[0], /ready_for_review \(got the default types\)/);
  assert.match(workflowProblems(`on: [pull_request]\n${job}`)[0], /ready_for_review/);
  assert.match(workflowProblems(`on:\n  pull_request_target:\n    types: [opened]\n${job}`)[0], /pull_request_target/);
});

test("flags a job without the guard and a job that only negates it", () => {
  const yml = `on:\n  pull_request:\n${TYPES}${CONC}jobs:\n  a:\n    runs-on: x\n  b:\n    if: "false || (${DRAFT_GUARD})"\n`;
  const p = workflowProblems(yml);
  assert.equal(p.length, 2);
  assert.match(p[0], /job "a"/);
  assert.match(p[1], /job "b"/);
});

test("a job that needs a gated job is gated, unless a status function overrides the skip", () => {
  const yml = `on:\n  pull_request:\n${TYPES}${CONC}jobs:\n  a:\n    if: ${G}\n  b:\n    needs: [a]\n  c:\n    needs: b\n    if: always()\n  d:\n    needs: b\n    if: \${{ !cancelled() }}\n`;
  assert.deepEqual(
    workflowProblems(yml).map((p) => p.match(/job "(\w)"/)[1]),
    ["c", "d"]
  );
});

test("accepts the guard combined with a further condition", () => {
  assert.ok(startsWithGuard(`\${{ (${DRAFT_GUARD}) && (always()) }}`));
  assert.ok(startsWithGuard(DRAFT_GUARD));
  assert.ok(!startsWithGuard(`always() && (${DRAFT_GUARD})`));
  assert.ok(!startsWithGuard("github.event.pull_request.draft == false"));
});

test("a status-function job is gated when it requires a gated need's success", () => {
  const head = `on:\n  pull_request:\n${TYPES}${CONC}jobs:\n  a:\n    if: ${G}\n  b:\n    needs: a\n`;
  const ok = `${head}  p:\n    needs: [b]\n    if: \${{ !cancelled() && needs.b.result == 'success' }}\n`;
  assert.deepEqual(workflowProblems(ok), []);
  const or = `${head}  p:\n    needs: [b]\n    if: \${{ !cancelled() && needs.b.result == 'success' || always() }}\n`;
  assert.match(workflowProblems(or)[0], /job "p"/);
  const other = `${head}  u:\n    runs-on: x\n  p:\n    needs: [b, u]\n    if: \${{ always() && needs.u.result == 'success' }}\n`;
  assert.deepEqual(
    workflowProblems(other).map((p) => p.match(/job "(\w)"/)[1]),
    ["u", "p"]
  );
  assert.deepEqual(conjuncts("a && (b || c) && 'x && y'"), ["a", "(b || c)", "'x && y'"]);
});

test("flags a PR workflow without a concurrency group", () => {
  const yml = `on:\n  pull_request:\n${TYPES}jobs:\n  a:\n    if: ${G}\n`;
  assert.deepEqual(workflowProblems(yml), ["a pull_request workflow needs a concurrency group keyed on the PR"]);
});

test("leaves workflows without a PR trigger alone", () => {
  assert.deepEqual(
    workflowProblems("on:\n  push:\n  schedule:\n    - cron: '0 0 * * *'\njobs:\n  a:\n    runs-on: x\n"),
    []
  );
});

test("a workflow_run child of a PR workflow must skip PR-originated runs", () => {
  const bad = "on:\n  workflow_run:\n    workflows: [ci]\n    types: [completed]\njobs:\n  a:\n    runs-on: x\n";
  assert.match(workflowProblems(bad, new Set(["ci"]))[0], /workflow_run.event != 'pull_request'/);
  assert.deepEqual(workflowProblems(bad, new Set(["other"])), []);
  const good = bad.replace(
    "    runs-on: x",
    "    if: github.event.workflow_run.event != 'pull_request'\n    runs-on: x"
  );
  assert.deepEqual(workflowProblems(good, new Set(["ci"])), []);
});

test("every workflow in .github/workflows waits for ready and skips drafts", () => {
  assert.deepEqual(checkDir(WORKFLOWS), []);
});

test("web-new-required is never reported under its required name by a draft run", () => {
  const wf = parse(readFileSync(join(WORKFLOWS, "web-new.yml"), "utf8"), { version: "1.2" });
  const name = String(wf.jobs.required.name);
  assert.match(name, /github\.event\.pull_request\.draft/);
  assert.ok(startsWithGuard(wf.jobs.required.if));
});

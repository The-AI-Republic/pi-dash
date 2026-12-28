// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist, sample step: the pure half.
//
// The sample asks a runner in the setup project to have its agent write
// one file into the runner's working directory. The runner checks the
// file itself and reports what it found; the server checks that report
// again and, only when it passes, posts the content on the sample issue
// and moves the issue to a completed state. So the page calls a sample
// verified only when both hold: the run completed with a result, and
// the sample issue sits in a completed state. setupSampleApi.ts reads
// those facts.
import { RunnerSampleResult } from "@open-dash/api-client";
import type { AgentRun, Runner, RunnerList, RunStatus } from "@open-dash/api-client";

/** Run statuses after which the run never changes again (the server's terminal set). */
const FINAL_RUN_STATUSES: ReadonlySet<RunStatus> = new Set(["completed", "failed", "cancelled", "refused", "blocked"]);

export function isFinalRunStatus(status: RunStatus): boolean {
  return FINAL_RUN_STATUSES.has(status);
}

/**
 * Runners the sample can start on: connected, not revoked, not paused.
 * Online ones come before busy ones, then by name, so the default pick
 * is stable whatever order the list arrives in.
 */
export function pickSampleRunners(rows: RunnerList): Runner[] {
  const usable = rows.filter(
    (row) =>
      (row.status === "online" || row.status === "busy") &&
      row.revoked_at === null &&
      (row.paused_at === null || row.paused_at === undefined)
  );
  const rank = (row: Runner): number => (row.status === "online" ? 0 : 1);
  usable.sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
  return usable;
}

/** The runner's own report on the sample file, or null when the run carries none. */
export function readSampleResult(run: AgentRun): RunnerSampleResult | null {
  const raw = run.done_payload?.["sample_result"];
  const parsed = RunnerSampleResult.safeParse(raw);
  return parsed.success ? parsed.data : null;
}

/** What the sample step shows about one run. */
export type SampleView =
  | { kind: "running"; status: RunStatus }
  | { kind: "verified"; result: RunnerSampleResult }
  | { kind: "unconfirmed" }
  | { kind: "failed"; message: string };

/**
 * Turn a run (and, once it completed, the sample issue's state group)
 * into what the step shows. `issueStateGroup` is undefined while it is
 * still being read.
 */
export function deriveSampleView(run: AgentRun, issueStateGroup: string | null | undefined): SampleView {
  if (!isFinalRunStatus(run.status)) return { kind: "running", status: run.status };
  if (run.status !== "completed") return { kind: "failed", message: sampleFailureMessage(run) };
  const result = readSampleResult(run);
  if (result === null || !result.verified) return { kind: "unconfirmed" };
  if (issueStateGroup === undefined) return { kind: "running", status: run.status };
  return issueStateGroup === "completed" ? { kind: "verified", result } : { kind: "unconfirmed" };
}

/** Why a sample run did not pass, in words a first-time admin can act on. */
export function sampleFailureMessage(run: Pick<AgentRun, "status" | "failure_reason" | "error">): string {
  // The runner's reason lands in failure_reason; error_code stays empty on that path.
  switch (run.failure_reason) {
    case "sample_rejected":
      return "The runner turned the sample down before starting the agent. The sample needs Claude Code or Codex at a supported version.";
    case "sample_verification_failed":
      return "The agent finished, but the runner did not find the expected file with the expected text in its working directory.";
    default:
      break;
  }
  if (run.status === "cancelled") return "The sample run was cancelled.";
  if (run.status === "blocked") return "The sample run stopped as blocked before it finished.";
  if (run.error !== "") return `The sample run did not finish: ${run.error}`;
  return "The sample run did not finish.";
}

/** The refusal codes a sample start can answer, mapped to what to do next. */
const START_REFUSALS: Record<string, string> = {
  runner_offline: "That runner is not connected right now. Start it on its machine and try again.",
  runner_paused: "That runner is paused. Resume it from its page and try again.",
  runner_outdated:
    "That runner's Open Dash CLI is too old to run the sample safely. Update the CLI on its machine, restart the runner and try again.",
  runner_revoked: "That runner has been revoked. Pick another runner.",
  runner_has_no_pod: "That runner is not in a pod. Enroll it into this project and try again.",
  not_project_member: "Only members of this project can run the sample here.",
  forbidden: "Only the runner's owner can run the sample on it.",
  runner_not_found: "That runner is no longer available. Check again for runners.",
  sample_running_elsewhere:
    "The sample is already running on another runner in this project. Wait for it to finish, or pick that runner to follow it.",
};

export const SAMPLE_START_FAILED_MESSAGE = "The sample could not be started. Nothing ran. Try again.";

/** The message for a refused start, from the `code` the server sends with it. */
export function sampleStartRefusalMessage(code: string | null): string {
  return (code !== null ? START_REFUSALS[code] : undefined) ?? SAMPLE_START_FAILED_MESSAGE;
}

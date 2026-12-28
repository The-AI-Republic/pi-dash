// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// State-aware run control (NEWPIDASH-306). One button owns every manual
// agent start on the full page, the peek and the inbox preview: the
// issue's workflow-state group decides the label and the write. Running
// groups (started/review/test) offer an extra run without touching the
// state; finished groups (completed/cancelled) offer rework back to
// In Progress; everything else starts a run by moving the issue to
// In Progress, which dispatches the agent through the state-transition
// trigger. Pure mapping only; IssueAgentActions.js owns the writes.

/** Which write the run row performs for the issue's state group. */
export type IssueRunAction = "start" | "extra" | "rework";

/** The row's label per action. */
export const ISSUE_RUN_ACTION_LABELS: Record<IssueRunAction, string> = {
  start: "Start Run",
  extra: "Start Extra Run",
  rework: "Rework",
};

/** State groups whose issues already have an agent running. */
export const AGENT_RUNNING_GROUPS: readonly string[] = ["started", "review", "test"];

/** State groups whose issues read as finished. */
export const AGENT_FINISHED_GROUPS: readonly string[] = ["completed", "cancelled"];

/**
 * The label/action mapping per state group. Null and unknown groups
 * (including triage and a missing state) start a run.
 */
export function selectIssueRunAction(group: string | null | undefined): IssueRunAction {
  if (group === "started" || group === "review" || group === "test") return "extra";
  if (group === "completed" || group === "cancelled") return "rework";
  return "start";
}

/** The states the Start/Rework target is picked from. */
export interface InProgressCandidate {
  id: string;
  name: string;
  group: string;
}

/**
 * The state Start and Rework move the issue to: the state named
 * "In Progress" when the project keeps it, else the first started-group
 * state in server order. Null when the project offers neither, and the
 * row stays inert then.
 */
export function selectInProgressStateId(states: readonly InProgressCandidate[]): string | null {
  return (
    states.find((state) => state.name === "In Progress")?.id ??
    states.find((state) => state.group === "started")?.id ??
    null
  );
}

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Runs presentation helpers (NEWFRONT-545). Pure functions keep the
// view code small and give the diagnostics, executor labels, transcript
// narration and page parsing one tested definition each.

import type { BadgeTone } from "@open-dash/kit";

export { parseRunsPage, runsHref, runsPageSearch } from "./runsPage.js";
import type { AgentRun, DevMachine, RunErrorDiagnostic, RunEvent, Runner } from "@open-dash/api-client";

import { PIDASH_AGENT_NAME, isOpenDashAgentRunner, runnerDisplayName } from "../../../shared/lib/runnerIdentity.js";

/** Footer text; only shown while the scope has runs. */
export function pageLabel(page: number, totalPages: number): string {
  return `Page ${page} of ${totalPages}`;
}

/**
 * Executor badge copy by kind alone. Legacy `managed_runner` rows ran on
 * the Pi Dash Agent; every other non-cloud run is the local runner.
 * The retired cloud kind reads with the frontend-owned retired label
 * (section 7.3): historical rows only.
 */
export function executorLabel(kind: AgentRun["executor_kind"]): string {
  if (kind === "cloud_agent") return "Cloud agent run (retired)";
  if (kind === "managed_runner") return PIDASH_AGENT_NAME;
  return "Local runner";
}

/**
 * Executor badge copy for one run (Pi Dash Agent design §11): the
 * label comes from the run's runner, so a run on a Pi Dash Agent reads
 * "Pi Dash Agent · <machine>". Falls back to the kind label while the
 * runner is unknown (not loaded, deleted, or never assigned).
 */
export function runExecutorLabel(
  run: Pick<AgentRun, "executor_kind" | "runner">,
  runners: readonly Runner[] | undefined
): string {
  const runner = run.runner === null ? undefined : runners?.find((entry) => entry.id === run.runner);
  if (runner !== undefined && run.executor_kind !== "cloud_agent" && isOpenDashAgentRunner(runner)) {
    return runnerDisplayName(runner);
  }
  return executorLabel(run.executor_kind);
}

export function executorTone(kind: AgentRun["executor_kind"]): BadgeTone {
  return kind === "cloud_agent" ? "accent" : "neutral";
}

/** The raw error text of a run, kept for the failure block. */
export function hasFailure(run: Pick<AgentRun, "error">): boolean {
  return run.error !== "";
}

const ERROR_KIND_LABELS: Readonly<Record<string, string>> = {
  agent_authentication: "Sign-in failed",
  agent_model_access: "Model unavailable",
  runner_registration: "Runner enrollment",
  runner_lifecycle: "Runner state",
  agent_stalled: "Agent made no progress",
  unknown: "Unclassified",
};

/** Human label for a diagnostic kind; unknown tokens read verbatim. */
export function errorKindLabel(kind: string): string {
  return ERROR_KIND_LABELS[kind] ?? kind;
}

const ERROR_SOURCE_TONES: Readonly<Record<RunErrorDiagnostic["source"], BadgeTone>> = {
  agent: "warning",
  opendash_runner: "accent",
  opendash_cloud: "accent",
  pidash_runner: "accent",
  pidash_cloud: "accent",
  unknown: "neutral",
};

export function errorSourceTone(source: RunErrorDiagnostic["source"]): BadgeTone {
  return ERROR_SOURCE_TONES[source];
}

/**
 * Narrative text carried by an agent message event. Only non-blank text
 * expands inline; every other event stays a metadata row (RUN-018).
 */
export function eventNarrative(event: Pick<RunEvent, "kind" | "payload">): string | null {
  if (event.kind !== "agent/message") return null;
  const text = event.payload["text"];
  return typeof text === "string" && text.trim() !== "" ? text : null;
}

/** The cloud agent's plain-language summary above the raw result payload. */
export function resultSummary(run: Pick<AgentRun, "executor_kind" | "done_payload">): string | null {
  if (run.executor_kind !== "cloud_agent" || run.done_payload === null) return null;
  const summary = run.done_payload["summary"];
  return typeof summary === "string" && summary.trim() !== "" ? summary : null;
}

/** Result payload serialized for the raw block. */
export function resultJson(payload: Record<string, unknown>): string {
  return JSON.stringify(payload, null, 2);
}

/** Started time as a locale string; a run that never started shows a dash. */
export function startedLabel(run: Pick<AgentRun, "started_at" | "created_at">): string {
  const value = run.started_at ?? run.created_at;
  return new Date(value).toLocaleString();
}

/** Clock time for one event row. */
export function eventTime(iso: string): string {
  return new Date(iso).toLocaleTimeString();
}

/**
 * Whether the signed-in user may view this run's local transcript
 * (PDASHOSS01-178): only the owner of the run's runner and, when one is
 * attached, of its dev machine. The server enforces the same rule and
 * answers 403 (before contacting the runner) to everyone else, including
 * workspace admins and the run creator; this only decides whether to show
 * the button. `runners` must be the workspace-wide list (a project-scoped
 * list hides a runner in another project's pod), and `machines` is the
 * caller's own dev-machine list, so membership means the caller owns the
 * attached machine. A deleted runner clears `run.runner`, and the server
 * treats that as 403 for everyone, so the button stays hidden.
 */
export function canViewRunTranscript(
  run: Pick<AgentRun, "runner"> | null | undefined,
  runners: readonly Pick<Runner, "id" | "owner" | "dev_machine">[] | undefined,
  machines: readonly Pick<DevMachine, "id">[] | undefined,
  userId: string | null | undefined
): boolean {
  if (run === null || run === undefined || userId === null || userId === undefined) return false;
  if (run.runner === null) return false;
  const runner = runners?.find((entry) => entry.id === run.runner);
  if (runner === undefined || runner.owner !== userId) return false;
  if (runner.dev_machine === null || runner.dev_machine === undefined) return true;
  return machines?.some((machine) => machine.id === runner.dev_machine) === true;
}

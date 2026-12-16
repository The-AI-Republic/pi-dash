// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist, sample step: server reads and the start.
//
// The start is safe to repeat on one runner: the server answers that
// runner's run in flight, or the one it already passed, instead of
// starting another, so a double click, a reload or a second tab never
// adds a run. A start after a failed run runs the sample again. Progress
// is read from the run itself, once when the step shows it and again
// each time the admin asks (the god-mode console never polls or
// refetches on focus, ADM-069), and the verdict from the sample issue's
// state (setupSample.ts). A sample that already
// passed is found again from the project's runs, so it shows after a
// reload even when no runner is connected any more.
import {
  getIssue,
  getRun,
  isApiError,
  listRunners,
  listRuns,
  listStates,
  startRunnerSample,
  type AgentRun,
  type ApiClient,
  type RunnerSampleStart,
} from "@open-dash/api-client";
import { mutationOptions, queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import * as React from "react";

import { getAppClient } from "../../core/api/client.js";
import { pickSampleRunners, readSampleResult } from "./setupSample.js";

export const setupSampleKeys = {
  runners: (projectId: string) => ["admin", "setup", "sample", "runners", projectId] as const,
  run: (runId: string) => ["admin", "setup", "sample", "run", runId] as const,
  passed: (projectId: string) => ["admin", "setup", "sample", "passed", projectId] as const,
  issueState: (issueId: string, runId: string) => ["admin", "setup", "sample", "issue-state", issueId, runId] as const,
};

/** The wait between the bounded re-reads of the sample issue's state. */
export const SAMPLE_ISSUE_STATE_RETRY_DELAY_MS = 1500;

export interface SampleScope {
  workspaceId: string;
  workspaceSlug: string;
  projectId: string;
}

/** A refused start, with the server's `code` when it sent one. */
export class SampleStartRefusedError extends Error {
  readonly code: string | null;

  constructor(code: string | null, options?: { cause?: unknown }) {
    super(`The sample start was refused (${code ?? "unknown"}).`, options);
    this.name = "SampleStartRefusedError";
    this.code = code;
  }
}

function refusalCode(error: unknown): string | null {
  if (!isApiError(error)) return null;
  const body = error.body;
  if (typeof body === "object" && body !== null && "code" in body) {
    const code = (body as { code: unknown }).code;
    if (typeof code === "string") return code;
  }
  return typeof error.code === "string" && error.code !== "" ? error.code : null;
}

export function sampleRunnersQueryOptions(client: ApiClient, scope: SampleScope) {
  return queryOptions({
    queryKey: setupSampleKeys.runners(scope.projectId),
    queryFn: async () =>
      pickSampleRunners(
        await listRunners(client, scope.workspaceId, { projectId: scope.projectId, includeBundled: true })
      ),
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

/** Runners in the setup project that the sample can start on. */
export function useSampleRunners(scope: SampleScope) {
  return useQuery(sampleRunnersQueryOptions(getAppClient(), scope));
}

/** Start the sample, or get back the run the server already has for it. */
export async function startSample(client: ApiClient, runnerId: string): Promise<RunnerSampleStart> {
  try {
    return await startRunnerSample(client, runnerId);
  } catch (error) {
    if (isApiError(error) && error.status >= 400 && error.status < 500) {
      throw new SampleStartRefusedError(refusalCode(error), { cause: error });
    }
    throw error;
  }
}

export function startSampleMutationOptions(client: ApiClient, queryClient: QueryClient) {
  return mutationOptions({
    mutationFn: (runnerId: string) => startSample(client, runnerId),
    onSuccess: (started: RunnerSampleStart) => {
      queryClient.setQueryData(setupSampleKeys.run(started.run.id), started.run);
    },
  });
}

export function useStartSample() {
  return useMutation(startSampleMutationOptions(getAppClient(), useQueryClient()));
}

export function sampleRunQueryOptions(client: ApiClient, runId: string) {
  return queryOptions({
    queryKey: setupSampleKeys.run(runId),
    queryFn: () => getRun(client, runId),
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

/** The sample run: read when shown, and again on request ("Check progress"). */
export function useSampleRun(runId: string) {
  return useQuery(sampleRunQueryOptions(getAppClient(), runId));
}

/** The state group of the sample issue: "completed" once the server accepted the result. */
export async function readSampleIssueStateGroup(
  client: ApiClient,
  scope: SampleScope,
  issueId: string
): Promise<string | null> {
  const [issue, states] = await Promise.all([
    getIssue(client, scope.workspaceSlug, scope.projectId, issueId),
    listStates(client, scope.workspaceSlug, scope.projectId),
  ]);
  return states.find((row) => row.id === issue.state_id)?.group ?? null;
}

/** The sample issue was read and is not (yet) in a completed state. */
export class SampleIssueNotCompletedError extends Error {
  readonly group: string | null;

  constructor(group: string | null) {
    super(`The sample issue is in state group ${group ?? "unknown"}.`);
    this.name = "SampleIssueNotCompletedError";
    this.group = group;
  }
}

/**
 * The server moves the issue right after it records the run, so a read
 * that lands in between sees the old state: read again a few times
 * before calling a completed run unconfirmed.
 */
export const SAMPLE_ISSUE_STATE_RETRIES = 4;

export function sampleIssueStateQueryOptions(
  client: ApiClient,
  scope: SampleScope,
  issueId: string,
  run: AgentRun | undefined
) {
  const ready = run !== undefined && run.status === "completed" && readSampleResult(run)?.verified === true;
  return queryOptions({
    queryKey: setupSampleKeys.issueState(issueId, run?.id ?? ""),
    queryFn: async () => {
      const group = await readSampleIssueStateGroup(client, scope, issueId);
      if (group !== "completed") throw new SampleIssueNotCompletedError(group);
      return group;
    },
    enabled: ready,
    retry: SAMPLE_ISSUE_STATE_RETRIES,
    retryDelay: SAMPLE_ISSUE_STATE_RETRY_DELAY_MS,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

/** The sample issue's state group, read once the run reports a verified result. */
export function useSampleIssueState(scope: SampleScope, issueId: string, run: AgentRun | undefined) {
  return useQuery(sampleIssueStateQueryOptions(getAppClient(), scope, issueId, run));
}

/** How many of the project's newest runs are searched for a passed sample. */
export const SAMPLE_RUN_LOOKBACK = 200;

/**
 * The sample that already passed in this project, read without starting
 * anything: the newest completed run that reports a verified sample
 * result, when its issue sits in a completed state (the server moved it
 * there because it accepted the result). Null when there is none, or
 * when the sample issue was started again since.
 */
export async function findPassedSample(client: ApiClient, scope: SampleScope): Promise<RunnerSampleStart | null> {
  const page = await listRuns(client, {
    workspaceId: scope.workspaceId,
    projectId: scope.projectId,
    perPage: SAMPLE_RUN_LOOKBACK,
  });
  const run = page.results.find((row) => row.status === "completed" && readSampleResult(row)?.verified === true);
  if (run === undefined || run.work_item === null) return null;
  const [issue, states] = await Promise.all([
    getIssue(client, scope.workspaceSlug, scope.projectId, run.work_item),
    listStates(client, scope.workspaceSlug, scope.projectId),
  ]);
  if (states.find((row) => row.id === issue.state_id)?.group !== "completed") return null;
  return {
    created: false,
    issue: { id: issue.id, project_id: scope.projectId, sequence_id: issue.sequence_id, name: issue.name },
    run,
  };
}

export function passedSampleQueryOptions(client: ApiClient, scope: SampleScope) {
  return queryOptions({
    queryKey: setupSampleKeys.passed(scope.projectId),
    queryFn: () => findPassedSample(client, scope),
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

/** The project's already-passed sample, if any (see findPassedSample). */
export function usePassedSample(scope: SampleScope) {
  return useQuery(passedSampleQueryOptions(getAppClient(), scope));
}

/**
 * Records a sample the server just accepted as the project's passed
 * sample, so the step keeps showing it after the admin switches runner
 * instead of offering a new start the checklist no longer needs.
 */
export function useRecordPassedSample(scope: SampleScope): (passed: RunnerSampleStart) => void {
  const queryClient = useQueryClient();
  return React.useCallback(
    (passed: RunnerSampleStart) => queryClient.setQueryData(setupSampleKeys.passed(scope.projectId), passed),
    [queryClient, scope.projectId]
  );
}

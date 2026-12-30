// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Runner contracts: the overview list, the detail page, and the
// revoke/pause/delete row actions. Live agent telemetry rides along on the
// detail shape; slices derive the activity badge from it client-side.
import * as z from "zod/mini";
import { ApiClient } from "../client.js";
import { DevMachineMini } from "./dev-machines.js";
import { dateTime, nullableDateTime, nullableUuid, uuid } from "./fields.js";
import { PodMini } from "./pods.js";
import { AgentRun } from "./runs.js";

export const RUNNER_STATUSES = ["online", "offline", "busy", "revoked"] as const;
export type RunnerStatus = (typeof RUNNER_STATUSES)[number];

export const RUNNER_PROVISIONINGS = ["manual", "desktop_bundled"] as const;
export type RunnerProvisioning = (typeof RUNNER_PROVISIONINGS)[number];

/**
 * Whether a runner takes unpinned pod work (design §7): built-in
 * engines start `pinned_only`, own-agent runners `pod_member`.
 */
export const RUNNER_POD_DISPATCHES = ["pinned_only", "pod_member"] as const;
export type RunnerPodDispatch = (typeof RUNNER_POD_DISPATCHES)[number];

/** Environment facts the runner reports when it opens a session. */
export const RunnerDevMetadata = z.object({
  working_dir: z.optional(z.string()),
  /**
   * The agent's configured default model; absent when the agent uses its
   * own default, and on daemons that predate reporting it.
   */
  model: z.optional(z.string()),
  /** The configured Codex reasoning effort; absent for the model default. */
  reasoning_effort: z.optional(z.string()),
});
export type RunnerDevMetadata = z.infer<typeof RunnerDevMetadata>;

/**
 * Volatile per-runner observability snapshot. Every reading is
 * nullable with null as unknown; the row itself is null until the
 * runner reports for the first time.
 */
export const RunnerLiveState = z.object({
  observed_run_id: nullableUuid(),
  last_event_at: nullableDateTime(),
  last_event_kind: z.nullable(z.string()),
  last_event_summary: z.nullable(z.string()),
  agent_pid: z.nullable(z.number()),
  agent_subprocess_alive: z.nullable(z.boolean()),
  approvals_pending: z.nullable(z.number()),
  input_tokens: z.nullable(z.number()),
  output_tokens: z.nullable(z.number()),
  total_tokens: z.nullable(z.number()),
  usage: z.record(z.string(), z.unknown()),
  llm_model: z.nullable(z.string()),
  turn_count: z.nullable(z.number()),
  updated_at: dateTime(),
});
export type RunnerLiveState = z.infer<typeof RunnerLiveState>;

/**
 * One runner row. `pod_detail` and the project behind it are always
 * present; `dev_machine_detail` is null for legacy enrollments, and
 * `enrolled_at` is null until the first token exchange.
 */
export const Runner = z.object({
  id: uuid(),
  name: z.string(),
  status: z.enum(RUNNER_STATUSES),
  host_label: z.string(),
  provisioning: z.enum(RUNNER_PROVISIONINGS),
  /** Absent on servers that predate engine pod membership. */
  pod_dispatch: z.optional(z.enum(RUNNER_POD_DISPATCHES)),
  os: z.string(),
  arch: z.string(),
  runner_version: z.string(),
  dev_metadata: RunnerDevMetadata,
  protocol_version: z.number(),
  capabilities: z.array(z.string()),
  last_heartbeat_at: nullableDateTime(),
  owner: uuid(),
  dev_machine: nullableUuid(),
  dev_machine_detail: z.nullable(DevMachineMini),
  visibility: z.number(),
  pod: uuid(),
  pod_detail: PodMini,
  live_state: z.nullable(RunnerLiveState),
  enrolled_at: nullableDateTime(),
  revoked_at: nullableDateTime(),
  revoked_reason: z.string(),
  /** Per-runner dispatch pause; optional for older servers. */
  paused_at: z.optional(nullableDateTime()),
  created_at: dateTime(),
  updated_at: dateTime(),
  /**
   * Hybrid-assignment answers, present only when the list was read with
   * `assignable_for` (design §7.4). Optional so plain list reads and
   * older backends still parse.
   */
  assignable: z.optional(z.boolean()),
  not_assignable_code: z.optional(z.string()),
  is_busy: z.optional(z.boolean()),
  queue_depth: z.optional(z.number()),
});
export type Runner = z.infer<typeof Runner>;

export const RunnerList = z.array(Runner);
export type RunnerList = z.infer<typeof RunnerList>;

export interface RunnerListScope {
  projectId?: string;
  podId?: string;
  /**
   * Include built-in engine runners. Servers before the engine-as-runner
   * change hide them by default; newer ones drop the filter and list
   * them always, so passing it is harmless there.
   */
  includeBundled?: boolean;
  /**
   * Hybrid-assignment eligibility read (design §7.4): an issue id, or
   * "new" for the create form. Each row then carries assignable,
   * not_assignable_code, is_busy and queue_depth.
   */
  assignableFor?: string;
}

/**
 * Runners in a workspace, optionally narrowed to a project or a
 * single pod. Private runners outside the caller's ownership stay
 * hidden. Most-recently-updated first.
 */
export async function listRunners(
  client: ApiClient,
  workspaceId: string,
  scope: RunnerListScope = {}
): Promise<RunnerList> {
  const path = "/api/runners/";
  const body = await client.getJson<unknown>(path, {
    query: {
      workspace: workspaceId,
      project: scope.projectId,
      pod: scope.podId,
      include_bundled: scope.includeBundled,
      assignable_for: scope.assignableFor,
    },
  });
  return client.parse(RunnerList, body, `GET ${path}`);
}

/** One runner row by id, with pod, machine, and live state nested. */
export async function getRunner(client: ApiClient, runnerId: string): Promise<Runner> {
  const path = `/api/runners/${runnerId}/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(Runner, body, `GET ${path}`);
}

/** Owner-only runner changes. */
export interface RunnerPatch {
  name?: string;
  /** Move to another pod (engines: only within their project). */
  pod?: string;
  /** "Add to pod" = pod_member, "Remove from pod" = pinned_only. */
  pod_dispatch?: RunnerPodDispatch;
}

/**
 * Rename, move between pods, or change pod membership. Owner only.
 * A move is refused with 409 `runner_busy` while a bound run is in
 * flight or queued for the runner, and an engine runner may only move
 * between pods of its own project. Answers the runner.
 */
export async function updateRunner(client: ApiClient, runnerId: string, patch: RunnerPatch): Promise<Runner> {
  const path = `/api/runners/${runnerId}/`;
  const envelope = await client.sendJson<unknown>("PATCH", path, { json: { ...patch } });
  return client.parse(Runner, envelope.data, `PATCH ${path}`);
}

/**
 * Revoke a runner for good: credentials die and in-flight runs are
 * settled, while the row stays for history. Idempotent. Answers
 * the updated row.
 */
export async function revokeRunner(client: ApiClient, runnerId: string): Promise<Runner> {
  const path = `/api/runners/${runnerId}/revoke/`;
  const envelope = await client.sendJson<unknown>("POST", path, {});
  return client.parse(Runner, envelope.data, `POST ${path}`);
}

/** A run the runner already holds when it is paused; it still finishes. */
export const RunnerInFlightRun = z.object({
  id: uuid(),
  status: z.string(),
});
export type RunnerInFlightRun = z.infer<typeof RunnerInFlightRun>;

/** The pause answer: the runner plus the runs it will still finish. */
export const RunnerPauseResult = z.extend(Runner, {
  in_flight_runs: z.array(RunnerInFlightRun),
});
export type RunnerPauseResult = z.infer<typeof RunnerPauseResult>;

/**
 * Pause dispatch to one runner: it stays connected but takes no new
 * work, and queued runs pinned to it are released to its pod. Runs it
 * already holds finish and are listed in `in_flight_runs`. Owner or
 * workspace admin; 409 `runner_revoked` on a revoked runner.
 */
export async function pauseRunner(client: ApiClient, runnerId: string): Promise<RunnerPauseResult> {
  const path = `/api/runners/${runnerId}/pause/`;
  const envelope = await client.sendJson<unknown>("POST", path, {});
  return client.parse(RunnerPauseResult, envelope.data, `POST ${path}`);
}

/** Clear a runner's pause so dispatch resumes. Answers the runner. */
export async function resumeRunner(client: ApiClient, runnerId: string): Promise<Runner> {
  const path = `/api/runners/${runnerId}/resume/`;
  const envelope = await client.sendJson<unknown>("POST", path, {});
  return client.parse(Runner, envelope.data, `POST ${path}`);
}

/** The sample issue a sample start resolved to. */
export const RunnerSampleIssue = z.object({
  id: uuid(),
  project_id: uuid(),
  sequence_id: z.number(),
  name: z.string(),
});
export type RunnerSampleIssue = z.infer<typeof RunnerSampleIssue>;

/**
 * The sample start answer. `created` is false when the server handed
 * back this runner's run already in flight, or the one it already
 * passed, instead of starting another.
 */
export const RunnerSampleStart = z.object({
  created: z.boolean(),
  issue: RunnerSampleIssue,
  run: AgentRun,
});
export type RunnerSampleStart = z.infer<typeof RunnerSampleStart>;

/** What a verified sample run reports in `done_payload.sample_result`. */
export const RunnerSampleResult = z.object({
  file_name: z.string(),
  content: z.string(),
  sha256: z.string(),
  verified: z.boolean(),
});
export type RunnerSampleResult = z.infer<typeof RunnerSampleResult>;

/**
 * Start the first-run sample on one runner: the runner's project gets
 * its one sample issue and one run on it. A repeated start on the same
 * runner answers its run in flight or the one it already passed; any
 * other start (after a failure, or on another runner) starts a new one.
 * Refusals are 404 `runner_not_found`, 403 `forbidden` /
 * `not_project_member`, and 409 `runner_revoked`, `runner_has_no_pod`,
 * `runner_paused`, `runner_offline` or `sample_running_elsewhere` (the
 * sample is in flight on another runner of the project).
 */
export async function startRunnerSample(client: ApiClient, runnerId: string): Promise<RunnerSampleStart> {
  const path = `/api/runners/${runnerId}/sample/`;
  const envelope = await client.sendJson<unknown>("POST", path, {});
  return client.parse(RunnerSampleStart, envelope.data, `POST ${path}`);
}

/**
 * Settings of a runner that live on its machine. Absent fields are left
 * as they are; `model` / `reasoning_effort` `""` fall back to the agent's
 * default. The project is never changeable: add a new runner instead.
 */
export interface RunnerReconfigure {
  working_dir?: string;
  agent?: string;
  model?: string;
  reasoning_effort?: string;
}

export const RunnerReconfigureAccepted = z.object({ request_id: uuid() });
export type RunnerReconfigureAccepted = z.infer<typeof RunnerReconfigureAccepted>;

/**
 * Send a settings change to the runner's machine. The daemon applies it
 * and restarts only that runner; poll {@link getRunnerReconfigureStatus}
 * for the outcome. Refused with 409 `machine_offline`, `runner_busy`,
 * `runner_revoked` or `no_dev_machine`, and 400 for the Pi Dash Agent.
 */
export async function reconfigureRunner(
  client: ApiClient,
  runnerId: string,
  changes: RunnerReconfigure
): Promise<RunnerReconfigureAccepted> {
  const path = `/api/runners/${runnerId}/reconfigure/`;
  const envelope = await client.sendJson<unknown>("POST", path, { json: { ...changes } });
  return client.parse(RunnerReconfigureAccepted, envelope.data, `POST ${path}`);
}

export const RUNNER_RECONFIGURE_STATUSES = ["pending", "ok", "error"] as const;

/** The daemon's answer to a reconfigure; unknown ids answer 404. */
export const RunnerReconfigureStatus = z.object({
  request_id: uuid(),
  status: z.enum(RUNNER_RECONFIGURE_STATUSES),
  runner_id: z.optional(z.string()),
  runner_name: z.optional(z.string()),
  error: z.optional(z.string()),
});
export type RunnerReconfigureStatus = z.infer<typeof RunnerReconfigureStatus>;

/** Read one reconfigure request until it leaves `pending`. */
export async function getRunnerReconfigureStatus(
  client: ApiClient,
  runnerId: string,
  requestId: string
): Promise<RunnerReconfigureStatus> {
  const path = `/api/runners/${runnerId}/reconfigure/${requestId}/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(RunnerReconfigureStatus, body, `GET ${path}`);
}

/**
 * Drop a runner: in-flight runs are tombstoned as cancelled, the row
 * is removed, and historic runs survive with a cleared runner link.
 * Cascades the teardown to the daemon unless `purgeLocal` is false.
 * Answers 204 with no body.
 */
export async function deleteRunner(
  client: ApiClient,
  runnerId: string,
  options: { purgeLocal?: boolean } = {}
): Promise<number> {
  const purge = options.purgeLocal ?? true;
  const response = await client.delete(`/api/runners/${runnerId}/`, {
    query: { purge_local: purge ? "true" : "false" },
  });
  return response.status;
}

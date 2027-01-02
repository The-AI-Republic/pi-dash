// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Agent thin slice for the issues widgets: the typed agent-status
// read the issue detail carries, with its token figures. Run-level
// contracts (runs, dispatches, cancel, re-tick) live in the runners
// area; the widgets consume them from there. The two small run
// shapes below live here instead of runs.js on purpose: the agent
// summary embeds them, the summary is read on first paint, and
// keeping them here keeps the full runs module out of the shell's
// initial bundle (size gate, apps/web_new/.size-limit.mjs).
import * as z from "zod/mini";
import { nullableDateTime, nullableUuid, uuid } from "./fields.js";

export const RUN_ERROR_SOURCES = [
  "agent",
  "opendash_runner",
  "opendash_cloud",
  "pidash_runner",
  "pidash_cloud",
  "unknown",
] as const;
export type RunErrorSource = (typeof RUN_ERROR_SOURCES)[number];

/**
 * Structured failure diagnosis. Present on the detail fetch when the
 * run carries error text; the list fetch always answers null.
 */
/**
 * Who ran out of quota and when it resets (PDASHOSS01-435). The server
 * sends it only for a provider quota failure; every key may be null.
 */
export const RunQuotaContext = z.object({
  provider: z.nullable(z.string()),
  runner_name: z.nullable(z.string()),
  resets_at: z.nullable(z.string()),
  provider_message: z.nullable(z.string()),
});
export type RunQuotaContext = z.infer<typeof RunQuotaContext>;

export const RunErrorDiagnostic = z.object({
  source: z.enum(RUN_ERROR_SOURCES),
  source_label: z.string(),
  kind: z.string(),
  summary: z.string(),
  action: z.string(),
  /** The stored canonical reason; detail reads only, optional for older servers. */
  failure_reason: z.optional(z.nullable(z.string())),
  quota: z.optional(z.nullable(RunQuotaContext)),
});
export type RunErrorDiagnostic = z.infer<typeof RunErrorDiagnostic>;

/**
 * Why a queued run has not dispatched yet (hybrid assignment,
 * design §14.3). Computed, never stored. Pinned runs name their pin;
 * unpinned shared-queue runs carry the starter-only wait
 * (`no_starter_runner_available`) with a null runner. `reason`
 * stays an open string (runner_offline, runner_busy,
 * runner_not_permitted, no_starter_runner_available, dispatching);
 * `releasable` tells the client whether the requester may release
 * this run to the pod.
 */
export const DispatchWait = z.object({
  reason: z.string(),
  pin_kind: z.string(),
  runner: z.nullable(uuid()),
  runner_name: z.nullable(z.string()),
  queued_at: nullableDateTime(),
  runner_last_seen_at: nullableDateTime(),
  runs_ahead: z.number(),
  pause_reason: z.optional(z.nullable(z.string())),
  expires_at: z.optional(nullableDateTime()),
  releasable: z.boolean(),
});
export type DispatchWait = z.infer<typeof DispatchWait>;

/**
 * Machine-level queue wait (NEWPIDASH-241 T7): distinct from dispatch_wait
 * (cloud-level). Only phase/position/queued/reported/active/limit are
 * workspace-visible; no admission/session IDs, no cross-workspace runner lists.
 * Additive: old backends omit it, old clients ignore it.
 */
export const CapacityWait = z.object({
  phase: z.string(),
  queue_position: z.nullable(z.number()),
  queued_at: z.nullable(z.string()),
  reported_at: z.nullable(z.string()),
  active: z.nullable(z.number()),
  limit: z.nullable(z.number()),
});
export type CapacityWait = z.infer<typeof CapacityWait>;

/** The per-issue continuation clock as the detail read carries it. */
export const AgentTicker = z.object({
  enabled: z.boolean(),
  user_disabled: z.boolean(),
  used: z.number(),
  tick_count: z.number(),
  granted: z.number(),
  waited: z.number(),
  max_ticks: z.number(),
  remaining: z.nullable(z.number()),
  interval_seconds: z.number(),
  next_run_at: nullableDateTime(),
  last_tick_at: nullableDateTime(),
  disarm_reason: z.string(),
  pending_entry: z.boolean(),
  can_re_tick: z.boolean(),
});
export type AgentTicker = z.infer<typeof AgentTicker>;

/** Live runner heartbeat for the observed run, when one reports. */
export const AgentLiveState = z.object({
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
  llm_model: z.nullable(z.string()),
  turn_count: z.nullable(z.number()),
  updated_at: nullableDateTime(),
});
export type AgentLiveState = z.infer<typeof AgentLiveState>;

/** One run as the issue detail embeds it. */
export const AgentRunSummary = z.object({
  id: uuid(),
  status: z.string(),
  executor_kind: z.string(),
  // Dropped with the worktree-pool columns (PDASHOSS01-156): current
  // servers omit it, older ones still send it.
  queue_position: z.optional(z.nullable(z.number())),
  runner: nullableUuid(),
  runner_name: z.nullable(z.string()),
  /**
   * Hybrid-assignment pin (design §14.3), mirroring the run contract.
   * Optional so backends that predate the waiting state still parse.
   */
  pinned_runner: z.optional(nullableUuid()),
  pinned_runner_name: z.optional(z.nullable(z.string())),
  pin_kind: z.optional(z.string()),
  dispatch_wait: z.optional(z.nullable(DispatchWait)),
  capacity_wait: z.optional(z.nullable(CapacityWait)),
  created_at: nullableDateTime(),
  assigned_at: nullableDateTime(),
  started_at: nullableDateTime(),
  ended_at: nullableDateTime(),
  cancel_requested_at: z.optional(nullableDateTime()),
  cancel_reason: z.optional(z.string()),
  done_payload: z.unknown(),
  error: z.string(),
  error_code: z.string(),
  error_diagnostic: z.nullable(RunErrorDiagnostic),
  llm_model: z.string(),
  input_tokens: z.nullable(z.number()),
  output_tokens: z.nullable(z.number()),
  total_tokens: z.nullable(z.number()),
  live_state: z.nullable(AgentLiveState),
});
export type AgentRunSummary = z.infer<typeof AgentRunSummary>;

/**
 * Agent status on the issue detail: null without runs or a ticker.
 * The cumulative token total rides optional until the backend
 * aggregate (main#446) lands; per-run and live token figures are
 * present today.
 */
export const AgentStatus = z.object({
  ticker: z.nullable(AgentTicker),
  active_run: z.nullable(AgentRunSummary),
  latest_run: z.nullable(AgentRunSummary),
  run_count: z.number(),
  total_tokens: z.optional(z.nullable(z.number())),
});
export type AgentStatus = z.infer<typeof AgentStatus>;

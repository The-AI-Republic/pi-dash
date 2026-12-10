/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useCallback, useEffect, useMemo, useState } from "react";
import type { LucideIcon } from "lucide-react";
import { CircleAlert, CircleCheck, CirclePause, CircleX, Clock3, LoaderCircle, RotateCw } from "lucide-react";
import { useTranslation } from "@pi-dash/i18n";
// pi dash imports
import { Badge } from "@pi-dash/propel/badge";
import type { TBadgeVariant } from "@pi-dash/propel/badge";
import { Button } from "@pi-dash/propel/button";
import { Tooltip } from "@pi-dash/propel/tooltip";
import type {
  TAgentRunStatus,
  TIssue,
  TIssueAgentRunSummary,
  TIssueAgentStatus,
  TIssueAgentTicker,
} from "@pi-dash/types";
import { AlertModalCore } from "@pi-dash/ui";
import { cn } from "@pi-dash/utils";
// hooks
import { usePlatformOS } from "@/hooks/use-platform-os";
// local imports
import type { TIssueOperations } from "./root";
import { useAbortRun } from "./use-abort-run";
import { useReTick } from "./use-re-tick";

type TranslationFn = ReturnType<typeof useTranslation>["t"];

type AgentStatusView = {
  title: string;
  detail: string | null;
  badge: string;
  badgeVariant: TBadgeVariant;
  icon: LucideIcon;
  iconClassName: string;
};

type Props = {
  workspaceSlug: string;
  projectId: string;
  issueId: string;
  issue: TIssue;
  issueOperations: TIssueOperations;
};

const ACTIVE_RUN_STATUSES = new Set<TAgentRunStatus>([
  "queued",
  "assigned",
  "running",
  "cancel_requested",
  "awaiting_approval",
  "awaiting_reauth",
  "paused_awaiting_input",
]);
const AGENT_STATUS_POLL_INTERVAL_MS = 15_000;
const MAX_SCHEDULED_REFRESH_DELAY_MS = 2_147_483_647;

function truncate(value: string, maxLength = 140): string {
  if (value.length <= maxLength) return value;
  return `${value.slice(0, maxLength - 3)}...`;
}

function formatRelativePast(timestamp: string | null | undefined, now: number, t: TranslationFn): string | null {
  if (!timestamp) return null;
  const diffMs = now - new Date(timestamp).getTime();
  if (Number.isNaN(diffMs) || diffMs < 0) return null;
  const minutes = Math.max(1, Math.round(diffMs / 60000));
  if (minutes < 60) return t("{count}m ago", { count: minutes });
  const hours = Math.round(minutes / 60);
  if (hours < 24) return t("{count}h ago", { count: hours });
  return t("{count}d ago", { count: Math.round(hours / 24) });
}

function formatUntil(timestamp: string | null | undefined, now: number, t: TranslationFn): string | null {
  if (!timestamp) return null;
  const diffMs = new Date(timestamp).getTime() - now;
  if (Number.isNaN(diffMs)) return null;
  if (diffMs <= 0) return t("due now");
  const minutes = Math.max(1, Math.ceil(diffMs / 60000));
  if (minutes < 60) return t("{count}m", { count: minutes });
  const hours = Math.floor(minutes / 60);
  const remainingMinutes = minutes % 60;
  if (hours < 24)
    return remainingMinutes > 0
      ? t("{hours}h {minutes}m", { hours, minutes: remainingMinutes })
      : t("{count}h", { count: hours });
  const days = Math.floor(hours / 24);
  const remainingHours = hours % 24;
  return remainingHours > 0 ? t("{days}d {hours}h", { days, hours: remainingHours }) : t("{count}d", { count: days });
}

function formatRunDone(count: number, t: TranslationFn): string {
  const safeCount = Math.max(1, count);
  return t(safeCount === 1 ? "{count} run is done" : "{count} runs are done", {
    count: safeCount,
  });
}

/** Exported for tests — the wait arithmetic below is easy to get subtly wrong. */
export function formatTickBudget(ticker: TIssueAgentTicker | null | undefined, t: TranslationFn): string | null {
  if (!ticker) return null;
  // One pool per issue, spent in any stage; ``used`` falls back to the
  // pre-pool ``tick_count`` spelling for older payloads.
  const used = ticker.used ?? ticker.tick_count;
  const waited = ticker.waited ?? 0;
  if (ticker.max_ticks === -1) return t("{count} runs used, no cap", { count: used });
  // A wait run is a run: report the counters as they stand rather than
  // netting waits out of them (PDASHOSS01-211). `max_ticks` already carries
  // the ticks waits bought back, so 3 runs of which 3 waited read "3 of 13
  // runs used, 3 waits" — no clamp, and nothing can disagree with the
  // remaining count the prompt renders from the same numbers.
  const budget = t("{count} of {max} runs used", { count: used, max: ticker.max_ticks });
  if (waited === 0) return budget;
  // Same singular/plural shape as formatRunDone above.
  return `${budget}, ${t(waited === 1 ? "{count} wait" : "{count} waits", { count: waited })}`;
}

/** Exported for tests — `_stop_clock` retains `next_run_at`, so a disarmed
 * clock still carries a timestamp; the tile must gate on the clock being
 * armed (or an entry being queued), not on the timestamp existing. */
export function formatNextTick(
  ticker: TIssueAgentTicker | null | undefined,
  now: number,
  t: TranslationFn
): string | null {
  if (!ticker) return null;
  // A queued entry (design §4.5) is due now and starts the moment the
  // active run ends — say so instead of "due now".
  if (ticker.pending_entry) return t("queued");
  if (!ticker.enabled) return null;
  return formatUntil(ticker.next_run_at, now, t);
}

/** Tokens, abbreviated the way ``RunnerAgentStatusPanel`` abbreviates them:
 * verbatim below a thousand, then ``12.8k`` / ``1.2M``. */
export function formatTokenCount(total: number): string {
  if (!Number.isFinite(total) || total <= 0) return "0";
  const rounded = Math.round(total);
  if (rounded < 1000) return String(rounded);
  // Pick the unit against the *rounded* value so 999,950 reads "1.0M"
  // rather than "1000.0k".
  if (rounded < 999_950) return `${(rounded / 1000).toFixed(1)}k`;
  return `${(rounded / 1_000_000).toFixed(1)}M`;
}

/** The issue's cumulative token total, including a run still in flight.
 *
 * ``status.total_tokens`` is summed server side over the issue's run rows,
 * but a run's usage is only written to its row when it pauses or ends — so
 * mid-run the sum usually omits the active run entirely, and for a *resumed*
 * run the row carries a stale total while the live state races ahead. Adding
 * only what the live state has beyond the row's own contribution covers both:
 * the whole live total when the row is unwritten, just the delta when it is
 * stale, and nothing once the row has caught up.
 *
 * Returns ``null`` when there is no figure at all (an older payload with no
 * ``total_tokens`` and no live state), so the caller can drop the tile rather
 * than assert a false zero.
 */
export function resolveIssueTokenTotal(status: TIssueAgentStatus | null | undefined): number | null {
  if (!status) return null;
  const stored =
    typeof status.total_tokens === "number" && Number.isFinite(status.total_tokens) ? status.total_tokens : null;
  const counted = status.active_run?.total_tokens ?? 0;
  const live = status.active_run?.live_state?.total_tokens;
  const liveDelta = typeof live === "number" && Number.isFinite(live) ? Math.max(0, live - counted) : 0;
  if (stored === null) return liveDelta > 0 ? liveDelta : null;
  return stored + liveDelta;
}

function getPayloadString(payload: Record<string, unknown> | null | undefined, key: string): string | null {
  const value = payload?.[key];
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

function getNestedPayloadString(
  payload: Record<string, unknown> | null | undefined,
  groupKey: string,
  key: string
): string | null {
  const group = payload?.[groupKey];
  if (!group || typeof group !== "object" || Array.isArray(group)) return null;
  return getPayloadString(group as Record<string, unknown>, key);
}

function getPayloadStringList(payload: Record<string, unknown> | null | undefined, key: string): string | null {
  const value = payload?.[key];
  if (!Array.isArray(value)) return null;
  const items = value.filter((item): item is string => typeof item === "string").map((item) => item.trim());
  const nonEmptyItems = items.filter(Boolean);
  return nonEmptyItems.length > 0 ? nonEmptyItems.join(", ") : null;
}

function getLiveDetail(run: TIssueAgentRunSummary, now: number, t: TranslationFn): string | null {
  const liveState = run.live_state;
  if (!liveState) return null;
  // With observability off only the watchdog's activity stamp is reported.
  const lastActivity = formatRelativePast(liveState.last_event_at ?? liveState.agent_last_activity_at, now, t);
  if (liveState.last_event_summary && lastActivity) {
    return `${truncate(liveState.last_event_summary)} (${lastActivity})`;
  }
  if (liveState.last_event_summary) return truncate(liveState.last_event_summary);
  if (lastActivity) return t("Last activity {time}", { time: lastActivity });
  return null;
}

/** Dedicated-runner waiting reason (§14.3, §23.5). pause_reason wins. */
export function formatDispatchWaitReason(
  wait: { reason: string; pause_reason?: string | null; runner_last_seen_at?: string | null; runs_ahead?: number },
  now: number,
  t: TranslationFn
): string {
  const lastSeen = wait.runner_last_seen_at ? formatRelativePast(wait.runner_last_seen_at, now, t) : null;
  switch (wait.reason) {
    case "runner_offline": {
      if (lastSeen) return t("offline, last seen {time}", { time: lastSeen });
      return t("offline");
    }
    case "runner_paused": {
      return formatPauseReason(wait.pause_reason ?? null, t);
    }
    case "runner_busy": {
      const ahead = wait.runs_ahead ?? 0;
      if (ahead > 0) return t("busy, {count} {runs} ahead", { count: ahead, runs: ahead === 1 ? t("run") : t("runs") });
      return t("busy");
    }
    case "runner_not_permitted": {
      return t("the runner can't take this issue");
    }
    case "dispatching": {
      return t("dispatching");
    }
    default:
      return wait.reason;
  }
}

function formatPauseReason(reason: string | null, t: TranslationFn): string {
  switch (reason) {
    case "dispatch_paused":
      return t("paused by its owner");
    case "owner_paused":
      return t("paused by its owner");
    case "engine_sign_in_required":
      return t("the engine's sign-in expired");
    case "gateway_session_revoked":
      return t("the gateway session was revoked");
    case "wallet_empty":
      return t("the wallet is empty");
    case "profile_unavailable":
      return t("the profile is unavailable");
    case "engine_disabled":
      return t("the engine is disabled");
    default:
      return reason ? t("paused: {reason}", { reason }) : t("paused");
  }
}

export function formatWaitingRunRecord(
  run: TIssueAgentRunSummary,
  ticker: TIssueAgentTicker | null | undefined,
  runCount: number,
  now: number,
  t: TranslationFn
): AgentStatusView | null {
  const wait = run.dispatch_wait;
  if (!wait || run.status !== "queued") return null;
  const runnerName = run.pinned_runner_name ?? wait.runner_name ?? run.runner_name ?? "runner";
  const reason = formatDispatchWaitReason(wait, now, t);
  const expires = wait.expires_at ? formatUntil(wait.expires_at, now, t) : null;
  const isDedicated = wait.pin_kind === "dedicated";
  const expiresSuffix =
    isDedicated && wait.reason !== "runner_busy" && wait.reason !== "dispatching" && expires
      ? t(" Fails at {time} if it does not reconnect.")
      : expires && isDedicated
        ? t(" Fails in {time}.")
        : "";
  const title = t("Waiting for runner {name}", { name: runnerName });
  const detail = `${reason}.${expiresSuffix}`;
  const badge =
    wait.reason === "runner_offline"
      ? t("Offline")
      : wait.reason === "runner_paused"
        ? t("Paused")
        : wait.reason === "runner_busy"
          ? wait.runs_ahead > 0
            ? t("{count} ahead", { count: wait.runs_ahead })
            : t("Busy")
          : t("Waiting");
  const badgeVariant = wait.reason === "runner_offline" || wait.reason === "runner_paused" ? "warning" : "neutral";
  return { title, detail, badge, badgeVariant, icon: Clock3, iconClassName: "text-warning-primary" };
}

/** Exported for tests — the run view always outranks getTickerOnlyView on
 * the detail page, so the stop_signal precedence lives here. */
export function getRunView(
  run: TIssueAgentRunSummary,
  ticker: TIssueAgentTicker | null | undefined,
  runCount: number,
  now: number,
  t: TranslationFn
): AgentStatusView {
  // Cloud runs stay RUNNING while a cancel is pending (the worker holds
  // capacity until it finalizes), so they show "Stopping" when the stamp
  // is present even though the status has not yet moved to cancel_requested.
  const isCloudCancelling = run.status === "running" && run.cancel_requested_at != null;
  if (isCloudCancelling) {
    const liveDetail = getLiveDetail(run, now, t);
    const runnerDetail = run.runner_name ? t("Runner: {name}", { name: run.runner_name }) : liveDetail;
    return {
      title: t("Stopping the AI agent"),
      detail: runnerDetail ?? t("Waiting for the runner to confirm cancellation."),
      badge: t("Stopping"),
      badgeVariant: "warning" as const,
      icon: LoaderCircle,
      iconClassName: "animate-spin text-warning-primary",
    };
  }
  const liveDetail = getLiveDetail(run, now, t);
  const runnerDetail = run.runner_name ? t("Runner: {name}", { name: run.runner_name }) : null;
  const nextTick = formatUntil(ticker?.next_run_at, now, t);
  const doneDetail =
    ticker?.enabled && nextTick
      ? t("{runs}, next ticking in {nextTick}", {
          runs: formatRunDone(runCount, t),
          nextTick,
        })
      : formatRunDone(runCount, t);
  const pausedDetail =
    getNestedPayloadString(run.done_payload, "autonomy", "question_for_human") ??
    getPayloadString(run.done_payload, "summary");
  const blockedDetail =
    getPayloadStringList(run.done_payload, "blockers") ??
    getNestedPayloadString(run.done_payload, "autonomy", "reason") ??
    getPayloadString(run.done_payload, "summary");

  switch (run.status) {
    case "queued": {
      const waiting = formatWaitingRunRecord(run, ticker, runCount, now, t);
      if (waiting) return waiting;
      return {
        title: t("AI agent is queued"),
        detail:
          run.executor_kind === "cloud_agent"
            ? t("Waiting for Pi Dash Cloud Agent capacity.")
            : (runnerDetail ?? t("Waiting for an available runner.")),
        badge: t("Queued"),
        badgeVariant: "neutral",
        icon: Clock3,
        iconClassName: "text-tertiary",
      };
    }
    case "assigned":
      return {
        title: t("AI agent is starting on this issue"),
        detail: runnerDetail,
        badge: t("Assigned"),
        badgeVariant: "brand",
        icon: LoaderCircle,
        iconClassName: "animate-spin text-accent-primary",
      };
    case "running":
      // The runner's passive-kill watchdog has seen no agent event for its
      // unhealthy threshold; the run is still going until the kill threshold.
      if (run.live_state?.agent_health === "unhealthy") {
        return {
          title: t("AI agent has gone quiet"),
          detail: liveDetail ?? runnerDetail,
          badge: t("Unhealthy"),
          badgeVariant: "warning",
          icon: CircleAlert,
          iconClassName: "text-warning-primary",
        };
      }
      return {
        title: t("AI agent is working on this issue"),
        detail:
          run.executor_kind === "cloud_agent"
            ? t("Pi Dash Cloud Agent is using the project's bounded tools.")
            : (liveDetail ?? runnerDetail),
        badge: t("Working"),
        badgeVariant: "brand",
        icon: LoaderCircle,
        iconClassName: "animate-spin text-accent-primary",
      };
    case "cancel_requested":
      return {
        title: t("Stopping the AI agent"),
        detail: runnerDetail ?? t("Waiting for the runner to confirm cancellation."),
        badge: t("Stopping"),
        badgeVariant: "warning",
        icon: LoaderCircle,
        iconClassName: "animate-spin text-warning-primary",
      };
    case "awaiting_approval":
      return {
        title: t("AI agent is waiting for approval"),
        detail: liveDetail ?? runnerDetail,
        badge: t("Approval"),
        badgeVariant: "warning",
        icon: CirclePause,
        iconClassName: "text-warning-primary",
      };
    case "awaiting_reauth":
      return {
        title: t("AI agent needs re-auth"),
        detail: runnerDetail,
        badge: t("Re-auth"),
        badgeVariant: "warning",
        icon: CircleAlert,
        iconClassName: "text-warning-primary",
      };
    case "paused_awaiting_input":
      return {
        title: t("AI agent is waiting for input"),
        detail: pausedDetail ? truncate(pausedDetail) : runnerDetail,
        badge: t("Paused"),
        badgeVariant: "warning",
        icon: CirclePause,
        iconClassName: "text-warning-primary",
      };
    case "blocked":
      return {
        title: t("AI agent is blocked on this issue"),
        detail: blockedDetail ? truncate(blockedDetail) : runnerDetail,
        badge: t("Blocked"),
        badgeVariant: "warning",
        icon: CircleAlert,
        iconClassName: "text-warning-primary",
      };
    case "failed": {
      const failureDetail = run.error_diagnostic
        ? `${run.error_diagnostic.source_label}: ${truncate(run.error_diagnostic.summary)}`
        : run.error
          ? truncate(run.error)
          : t("The latest run did not complete.");
      return {
        title: t("AI agent run failed"),
        detail: failureDetail,
        badge: t("Failed"),
        badgeVariant: "danger",
        icon: CircleAlert,
        iconClassName: "text-danger-primary",
      };
    }
    case "cancelled":
      return {
        title: t("AI agent run was cancelled"),
        detail: formatRelativePast(run.ended_at, now, t),
        badge: t("Cancelled"),
        badgeVariant: "neutral",
        icon: CirclePause,
        iconClassName: "text-tertiary",
      };
    case "refused":
      return {
        title: t("AI agent declined this request"),
        detail: run.error ? truncate(run.error) : t("The model provider refused the request."),
        badge: t("Refused"),
        badgeVariant: "danger",
        icon: CircleAlert,
        iconClassName: "text-danger-primary",
      };
    case "completed":
      // A stop_signal disarm is always produced by a run, so this run view —
      // not getTickerOnlyView — is what renders after the agent stops its own
      // clock (`active_run ?? latest_run` wins). Surface the stop here.
      if (ticker && !ticker.enabled && ticker.disarm_reason === "stop_signal") {
        return {
          title: t("AI agent ticking stopped by the agent"),
          detail: `${formatRunDone(runCount, t)} — ${t(
            "The agent decided no further automatic run would help here. A comment, state change or Run AI re-arms it."
          )}`,
          badge: t("Stopped"),
          badgeVariant: "neutral",
          icon: CirclePause,
          iconClassName: "text-tertiary",
        };
      }
      return {
        title: t("AI agent run completed"),
        detail: doneDetail,
        badge: t("Done"),
        badgeVariant: "success",
        icon: CircleCheck,
        iconClassName: "text-success-primary",
      };
    default: {
      // A status the union no longer carries. Today that is a historical
      // `waiting_for_worktree` row: PDASHOSS01-137 stopped emitting the status
      // but deliberately kept the enum member, and still counts it as
      // non-terminal — so the API hands such a row over as `active_run`.
      // Falling through to `completed` would report a run that never started
      // as a success, so render it neutrally with its raw status instead.
      const unknownStatus = String(run.status);
      return {
        title: t("AI agent run is in a retired state"),
        detail: runnerDetail ?? t("Reported status: {status}", { status: unknownStatus }),
        badge: unknownStatus,
        badgeVariant: "neutral",
        icon: Clock3,
        iconClassName: "text-tertiary",
      };
    }
  }
}

function getTickerOnlyView(ticker: TIssueAgentTicker, now: number, t: TranslationFn): AgentStatusView {
  const nextTick = formatUntil(ticker.next_run_at, now, t);
  if (ticker.enabled) {
    return {
      title: t("AI agent ticking is scheduled"),
      detail: nextTick ? t("Next ticking in {nextTick}", { nextTick }) : t("Waiting for the next scheduled tick."),
      badge: t("Scheduled"),
      badgeVariant: "brand",
      icon: Clock3,
      iconClassName: "text-accent-primary",
    };
  }

  if (ticker.user_disabled || ticker.disarm_reason === "user_disabled") {
    return {
      title: t("AI agent ticking is disabled"),
      detail: t("Automatic runs are turned off for this issue."),
      badge: t("Disabled"),
      badgeVariant: "neutral",
      icon: CirclePause,
      iconClassName: "text-tertiary",
    };
  }

  if (ticker.disarm_reason === "stop_signal") {
    return {
      title: t("AI agent ticking stopped by the agent"),
      detail: t(
        "The agent decided no further automatic run would help here. A comment, state change or Run AI re-arms it."
      ),
      badge: t("Stopped"),
      badgeVariant: "neutral",
      icon: CirclePause,
      iconClassName: "text-tertiary",
    };
  }

  if (ticker.disarm_reason === "failure_needs_human" || ticker.disarm_reason === "repeated_failure") {
    // The failure policy stopped the clock (PDASHOSS01-183): the last run
    // failed in a way a retry cannot fix (or kept failing identically).
    // The failure comment on the issue names the reason and the fix; the
    // Re-tick button re-arms without spending budget once it's fixed.
    return {
      title: t("AI agent ticking is paused after a failure"),
      detail:
        ticker.disarm_reason === "repeated_failure"
          ? t(
              "Several runs in a row failed the same way. Fix the cause from the failure comment, then press Re-tick to resume."
            )
          : t(
              "The last run failed in a way a retry cannot fix. Fix the cause from the failure comment, then press Re-tick to resume."
            ),
      badge: t("Needs attention"),
      badgeVariant: "warning",
      icon: CircleAlert,
      iconClassName: "text-warning-primary",
    };
  }

  if (ticker.disarm_reason === "cap_hit" || ticker.disarm_reason === "pool_spent") {
    return {
      title: t("AI agent run limit reached"),
      detail: formatTickBudget(ticker, t),
      badge: t("Limit"),
      badgeVariant: "warning",
      icon: CircleAlert,
      iconClassName: "text-warning-primary",
    };
  }

  return {
    title: t("AI agent ticking is off"),
    detail: formatTickBudget(ticker, t),
    badge: t("Off"),
    badgeVariant: "neutral",
    icon: CirclePause,
    iconClassName: "text-tertiary",
  };
}

function getAgentStatusView(issue: TIssue, now: number, t: TranslationFn): AgentStatusView | null {
  const status = issue.agent_status;
  const ticker = status?.ticker ?? issue.agent_ticker;
  const run = status?.active_run ?? status?.latest_run;

  if (run) return getRunView(run, ticker, status?.run_count ?? 1, now, t);
  if (ticker) return getTickerOnlyView(ticker, now, t);
  return null;
}

export function IssueAgentStatusPanel({ workspaceSlug, projectId, issueId, issue, issueOperations }: Props) {
  const { t } = useTranslation();
  const { isMobile } = usePlatformOS();
  const [now, setNow] = useState(() => Date.now());
  const status = issue.agent_status;
  const ticker = status?.ticker ?? issue.agent_ticker;
  const activeRun = status?.active_run;
  const activeRunStatus = activeRun?.status;
  const hasActiveAgentRun = Boolean(activeRunStatus && ACTIVE_RUN_STATUSES.has(activeRunStatus));
  const isCancelling =
    activeRunStatus === "cancel_requested" || (activeRun?.cancel_requested_at != null && activeRunStatus === "running");
  const canAbortActiveRun = hasActiveAgentRun && !isCancelling;
  const view = useMemo(() => getAgentStatusView(issue, now, t), [issue, now, t]);
  const canReTick = Boolean(ticker?.can_re_tick);
  const { reTick, isSubmitting: isReTicking } = useReTick();
  const { abortRun, isSubmitting: isAborting } = useAbortRun();
  const [showAbortConfirm, setShowAbortConfirm] = useState(false);

  const handleReTick = useCallback(async () => {
    const result = await reTick(issueId);
    // Refresh the card so the new budget / re-armed schedule shows even
    // when the grant was a no-op (state may have drifted since load).
    if (result) void issueOperations.fetch(workspaceSlug, projectId, issueId);
  }, [reTick, issueId, issueOperations, workspaceSlug, projectId]);

  const handleAbort = useCallback(async () => {
    if (!activeRun?.id) return;
    const aborted = await abortRun(activeRun.id);
    if (aborted) {
      setShowAbortConfirm(false);
      // Refresh so the card reflects the cancellation-in-progress state.
      void issueOperations.fetch(workspaceSlug, projectId, issueId);
    }
  }, [abortRun, activeRun?.id, issueOperations, workspaceSlug, projectId, issueId]);

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!hasActiveAgentRun) return;
    const timer = window.setInterval(() => {
      void issueOperations.fetch(workspaceSlug, projectId, issueId);
    }, AGENT_STATUS_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [hasActiveAgentRun, issueId, issueOperations, projectId, workspaceSlug]);

  useEffect(() => {
    if (hasActiveAgentRun || !ticker?.enabled || !ticker.next_run_at) return;
    const nextRunAt = new Date(ticker.next_run_at).getTime();
    if (Number.isNaN(nextRunAt)) return;
    const refreshDelay = Math.min(Math.max(nextRunAt - Date.now(), 0), MAX_SCHEDULED_REFRESH_DELAY_MS);
    const timer = window.setTimeout(() => {
      void issueOperations.fetch(workspaceSlug, projectId, issueId);
    }, refreshDelay);
    return () => window.clearTimeout(timer);
  }, [hasActiveAgentRun, issueId, issueOperations, projectId, ticker?.enabled, ticker?.next_run_at, workspaceSlug]);

  if (!view) return null;

  const Icon = view.icon;
  const nextTick = formatNextTick(ticker, now, t);
  const tickBudget = formatTickBudget(ticker, t);
  const tokenTotal = resolveIssueTokenTotal(status);

  return (
    <section className="mt-5 rounded border border-subtle bg-surface-2 px-3 py-3">
      <div className="flex items-start gap-2.5">
        <div className="flex size-7 shrink-0 items-center justify-center rounded-sm bg-layer-2">
          <Icon className={cn("size-4", view.iconClassName)} />
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex items-center justify-between gap-2">
            <h5 className="truncate text-body-xs-medium text-primary">{view.title}</h5>
            <Badge variant={view.badgeVariant} size="sm">
              {view.badge}
            </Badge>
          </div>
          {view.detail && <p className="mt-1 line-clamp-2 text-body-xs-regular text-tertiary">{view.detail}</p>}
        </div>
      </div>

      {(status?.run_count || nextTick || tickBudget || tokenTotal !== null) && (
        <div className="mt-3 grid grid-cols-2 gap-2 text-caption-sm-medium text-tertiary">
          {status?.run_count ? (
            <div className="rounded-sm bg-layer-2 px-2 py-1">
              <span className="block text-placeholder">{t("Runs")}</span>
              <span className="text-primary">{status.run_count}</span>
            </div>
          ) : null}
          {status?.latest_run ? (
            <div className="rounded-sm bg-layer-2 px-2 py-1">
              <span className="block text-placeholder">{t("Executor")}</span>
              <span className="text-primary">
                {status.latest_run.executor_kind === "cloud_agent" ? t("Pi Dash Cloud Agent") : t("Local Runner")}
              </span>
            </div>
          ) : null}
          {nextTick ? (
            <div className="rounded-sm bg-layer-2 px-2 py-1">
              <span className="block text-placeholder">{t("Next tick")}</span>
              <span className="text-primary">{nextTick}</span>
            </div>
          ) : null}
          {tickBudget ? (
            <div className="rounded-sm bg-layer-2 px-2 py-1">
              <span className="block text-placeholder">{t("Budget")}</span>
              <span className="text-primary">{tickBudget}</span>
            </div>
          ) : null}
          {tokenTotal !== null ? (
            <Tooltip
              tooltipContent={t(
                "Tokens reported across this issue's runs, including one still in progress. A run that ended before reporting usage counts as nothing, so treat this as a floor rather than a billing figure."
              )}
              isMobile={isMobile}
            >
              <div className="rounded-sm bg-layer-2 px-2 py-1">
                <span className="block text-placeholder">{t("Tokens")}</span>
                <span className="text-primary">{formatTokenCount(tokenTotal)}</span>
              </div>
            </Tooltip>
          ) : null}
        </div>
      )}

      {canReTick && (
        <div className="mt-3 flex flex-col gap-1.5">
          <Button
            variant="secondary"
            size="base"
            onClick={handleReTick}
            disabled={isReTicking}
            loading={isReTicking}
            className="w-full"
          >
            <RotateCw className="size-3.5 flex-shrink-0" />
            <span className="text-body-xs-medium">{t("Re-tick")}</span>
          </Button>
          <p className="text-caption-sm-regular text-tertiary">
            {t("Add more runs to this issue's budget and start the AI agent now.")}
          </p>
        </div>
      )}

      {canAbortActiveRun && activeRun?.id && (
        <div className="mt-3 flex flex-col gap-1.5">
          <Button
            variant="error-outline"
            size="base"
            onClick={() => setShowAbortConfirm(true)}
            disabled={isAborting}
            loading={isAborting}
            className="w-full"
          >
            <CircleX className="size-3.5 flex-shrink-0" />
            <span className="text-body-xs-medium">{t("Abort run")}</span>
          </Button>
          <p className="text-caption-sm-regular text-tertiary">
            {t("Signal the runner to stop the current AI agent run.")}
          </p>
        </div>
      )}

      <AlertModalCore
        isOpen={showAbortConfirm}
        handleClose={() => (isAborting ? null : setShowAbortConfirm(false))}
        handleSubmit={handleAbort}
        isSubmitting={isAborting}
        title={t("Abort run?")}
        content={t("The runner will stop this run as soon as it gets the signal.")}
        primaryButtonText={{ default: t("Abort run"), loading: t("Aborting") }}
      />
    </section>
  );
}

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";
import { AgentStatus } from "@open-dash/api-client";
import type { AgentRunSummary, DispatchWait, Issue } from "@open-dash/api-client";
import {
  selectWaitingBadge,
  selectWaitingRun,
  waitingBadgeLabel,
  waitingBannerText,
  waitingReasonText,
} from "./waiting.js";

const WAIT = {
  reason: "runner_offline",
  pin_kind: "dedicated",
  runner: "223e4567-e89b-12d3-a456-426614174001",
  runner_name: "gpu-box",
  queued_at: "2026-10-11T20:14:03Z",
  runner_last_seen_at: "2026-10-22T02:00:00Z",
  runs_ahead: 0,
  releasable: true,
} as DispatchWait;

function runSummary(overrides: Partial<AgentRunSummary> = {}): AgentRunSummary {
  return {
    id: "123e4567-e89b-12d3-a456-426614174000",
    status: "queued",
    executor_kind: "local_runner",
    queue_position: null,
    runner: null,
    runner_name: null,
    pinned_runner: "223e4567-e89b-12d3-a456-426614174001",
    pinned_runner_name: "gpu-box",
    pin_kind: "dedicated",
    dispatch_wait: WAIT,
    created_at: "2026-10-11T20:14:03Z",
    assigned_at: null,
    started_at: null,
    ended_at: null,
    done_payload: null,
    error: "",
    error_code: "",
    error_diagnostic: null,
    llm_model: "",
    input_tokens: null,
    output_tokens: null,
    total_tokens: null,
    live_state: null,
    ...overrides,
  };
}

function issueWith(activeRun: AgentRunSummary | null): Pick<Issue, "agent_status"> {
  return {
    agent_status:
      activeRun === null ? null : { ticker: null, active_run: activeRun, latest_run: activeRun, run_count: 1 },
  };
}

describe("selectWaitingRun", () => {
  it("selects a queued pinned run with its wait", () => {
    const waiting = selectWaitingRun(issueWith(runSummary()));
    expect(waiting?.run.id).toBe("123e4567-e89b-12d3-a456-426614174000");
    expect(waiting?.wait.reason).toBe("runner_offline");
    expect(waiting?.runnerName).toBe("gpu-box");
  });

  it("falls back to the wait's runner name without a pinned name", () => {
    const waiting = selectWaitingRun(issueWith(runSummary({ pinned_runner_name: null })));
    expect(waiting?.runnerName).toBe("gpu-box");
  });

  it("selects an unpinned shared-queue wait via the starter name", () => {
    const shared = {
      reason: "no_starter_runner_available",
      pin_kind: "locality",
      runner: null,
      runner_name: "Bob",
      queued_at: "2026-10-11T20:14:03Z",
      runner_last_seen_at: null,
      runs_ahead: 0,
      releasable: false,
    } as DispatchWait;
    const waiting = selectWaitingRun(
      issueWith(runSummary({ pinned_runner: null, pinned_runner_name: null, dispatch_wait: shared }))
    );
    expect(waiting?.wait.reason).toBe("no_starter_runner_available");
    expect(waiting?.runnerName).toBe("Bob");
  });

  it("reads a null runner name for a nameless shared-queue wait", () => {
    const waiting = selectWaitingRun(
      issueWith(
        runSummary({
          pinned_runner: null,
          pinned_runner_name: null,
          dispatch_wait: { ...WAIT, reason: "no_starter_runner_available", runner: null, runner_name: null },
        })
      )
    );
    expect(waiting?.runnerName).toBe(null);
  });

  it("reads nothing waiting without a queued pinned run", () => {
    expect(selectWaitingRun({ agent_status: null })).toBe(null);
    expect(selectWaitingRun(issueWith(null))).toBe(null);
    expect(selectWaitingRun(issueWith(runSummary({ status: "running" })))).toBe(null);
    expect(selectWaitingRun(issueWith(runSummary({ dispatch_wait: null })))).toBe(null);
    expect(selectWaitingRun(issueWith(runSummary({ dispatch_wait: undefined })))).toBe(null);
  });
});

describe("waitingReasonText", () => {
  const now = Date.parse("2026-10-22T04:00:00Z");

  it("names offline heartbeats, busy queues and the other reasons", () => {
    expect(waitingReasonText(WAIT, now)).toBe("offline, last seen 2 h ago");
    expect(waitingReasonText({ ...WAIT, runner_last_seen_at: null }, now)).toBe("offline");
    expect(waitingReasonText({ ...WAIT, reason: "runner_busy", runs_ahead: 3 }, now)).toBe("busy, 3 runs ahead");
    expect(waitingReasonText({ ...WAIT, reason: "runner_busy", runs_ahead: 1 }, now)).toBe("busy, 1 run ahead");
    expect(waitingReasonText({ ...WAIT, reason: "runner_busy", runs_ahead: 0 }, now)).toBe("busy");
    expect(waitingReasonText({ ...WAIT, reason: "runner_not_permitted" }, now)).toBe(
      "the runner can't take this issue"
    );
    expect(waitingReasonText({ ...WAIT, reason: "dispatching" }, now)).toBe("dispatching");
    expect(waitingReasonText({ ...WAIT, reason: "no_starter_runner_available" }, now)).toBe(
      "none of your runners is available"
    );
  });

  it("names paused runners by their pause reason", () => {
    expect(waitingReasonText({ ...WAIT, reason: "runner_paused", pause_reason: "dispatch_paused" }, now)).toBe(
      "paused by its owner"
    );
    expect(waitingReasonText({ ...WAIT, reason: "runner_paused", pause_reason: "owner_paused" }, now)).toBe(
      "paused by its owner"
    );
    expect(waitingReasonText({ ...WAIT, reason: "runner_paused", pause_reason: "wallet_empty" }, now)).toBe(
      "the wallet is empty"
    );
    expect(waitingReasonText({ ...WAIT, reason: "runner_paused", pause_reason: "engine_sign_in_required" }, now)).toBe(
      "Open Dash Agent's sign-in expired"
    );
    expect(waitingReasonText({ ...WAIT, reason: "runner_paused", pause_reason: null }, now)).toBe("paused");
  });

  it("surfaces unknown reasons as-is", () => {
    expect(waitingReasonText({ ...WAIT, reason: "tomorrow_problem" }, now)).toBe("tomorrow_problem");
  });
});

describe("waitingBannerText", () => {
  it("names the runner and the reason", () => {
    expect(waitingBannerText("gpu-box", WAIT, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "Waiting for runner gpu-box — offline, last seen 2 h ago."
    );
  });

  it("counts down to the dedicated bound while the runner is unavailable", () => {
    const wait = { ...WAIT, expires_at: "2026-10-22T16:00:00Z" };
    expect(waitingBannerText("gpu-box", wait, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "Waiting for runner gpu-box — offline, last seen 2 h ago. Fails at 12h if it does not reconnect."
    );
  });

  it("counts down to the dedicated bound while the runner is busy", () => {
    const wait = { ...WAIT, reason: "runner_busy", runs_ahead: 1, expires_at: "2026-10-22T06:00:00Z" };
    expect(waitingBannerText("gpu-box", wait, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "Waiting for runner gpu-box — busy, 1 run ahead. Fails in 2h."
    );
  });

  it("adds no bound for a locality pin", () => {
    const wait = { ...WAIT, pin_kind: "locality", expires_at: "2026-10-22T16:00:00Z" };
    expect(waitingBannerText("gpu-box", wait, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "Waiting for runner gpu-box — offline, last seen 2 h ago."
    );
  });

  it("names no runner for a shared-queue wait with no starter runner", () => {
    const wait = { ...WAIT, reason: "no_starter_runner_available", pin_kind: "locality" };
    expect(waitingBannerText("Bob", wait, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "None of your runners is available."
    );
    expect(waitingBannerText(null, wait, Date.parse("2026-10-22T04:00:00Z"))).toBe(
      "None of your runners is available."
    );
  });
});

describe("waitingBadgeLabel", () => {
  it("compacts every reason", () => {
    expect(waitingBadgeLabel(WAIT)).toBe("Offline");
    expect(waitingBadgeLabel({ ...WAIT, reason: "runner_paused" })).toBe("Paused");
    expect(waitingBadgeLabel({ ...WAIT, reason: "runner_busy", runs_ahead: 2 })).toBe("2 ahead");
    expect(waitingBadgeLabel({ ...WAIT, reason: "runner_busy", runs_ahead: 0 })).toBe("Busy");
    expect(waitingBadgeLabel({ ...WAIT, reason: "runner_not_permitted" })).toBe("Not permitted");
    expect(waitingBadgeLabel({ ...WAIT, reason: "dispatching" })).toBe("Dispatching");
    expect(waitingBadgeLabel({ ...WAIT, reason: "no_starter_runner_available" })).toBe("No runner");
    expect(waitingBadgeLabel({ ...WAIT, reason: "tomorrow_problem" })).toBe("tomorrow_problem");
  });
});

describe("selectWaitingBadge", () => {
  it("badges a waiting issue and clears a quiet one", () => {
    expect(selectWaitingBadge(issueWith(runSummary()))).toBe("Offline");
    expect(selectWaitingBadge(issueWith(null))).toBeUndefined();
  });
});

describe("server-shaped agent_status (review finding on #3568)", () => {
  // The issue payload's run exactly as the Rust issue serializer renders it
  // (`AgentRunView`, app_issues/serializers_detail.rs): the banner must find
  // the wait on `agent_status.active_run`, parsed through the real contract.
  const serverRun = {
    id: "123e4567-e89b-12d3-a456-426614174000",
    status: "queued",
    executor_kind: "local_runner",
    runner: null,
    runner_name: null,
    pinned_runner: null,
    pinned_runner_name: null,
    pin_kind: "locality",
    dispatch_wait: {
      reason: "no_starter_runner_available",
      pin_kind: "locality",
      runner: null,
      runner_name: "Bob",
      queued_at: "2026-12-22T10:00:00+00:00",
      runner_last_seen_at: null,
      runs_ahead: 0,
      pause_reason: null,
      expires_at: null,
      releasable: false,
    },
    created_at: "2026-12-22T10:00:00+00:00",
    assigned_at: null,
    started_at: null,
    ended_at: null,
    cancel_requested_at: null,
    cancel_reason: "",
    done_payload: null,
    error: "",
    error_code: "",
    failure_reason: "",
    error_diagnostic: null,
    llm_model: "",
    input_tokens: null,
    output_tokens: null,
    total_tokens: null,
    live_state: null,
  };

  it("shows the starter-only wait from the parsed issue payload", () => {
    const agent_status = AgentStatus.parse({
      ticker: null,
      active_run: serverRun,
      latest_run: serverRun,
      run_count: 1,
      total_tokens: 0,
    });
    const waiting = selectWaitingRun({ agent_status } as Pick<Issue, "agent_status">);
    expect(waiting?.wait.reason).toBe("no_starter_runner_available");
    expect(waitingBannerText(waiting?.runnerName ?? null, waiting!.wait)).toBe("None of your runners is available.");
  });
});

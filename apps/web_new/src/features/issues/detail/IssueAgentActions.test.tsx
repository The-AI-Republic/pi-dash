// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The issue-surface agent controls (RUN-046/RUN-048, NEWPIDASH-306):
// the state-aware run row dispatches an extra run or moves the issue to
// its In Progress state depending on the state group, the re-tick
// control obeys the server flag, and both invalidate the issue detail.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { AgentRun, AgentRunQueued, Issue, ReTickResponse } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const harness = vi.hoisted(() => ({
  triggerRun: vi.fn(),
  reTick: vi.fn(),
  moveToProgress: vi.fn(),
  refreshCallbacks: [] as Array<(() => Promise<unknown>) | undefined>,
}));

vi.mock("../../runners/index.js", () => ({
  useTriggerAgentRun: (options: { onSettledRefresh?: () => Promise<unknown> }) => {
    harness.refreshCallbacks.push(options.onSettledRefresh);
    return { triggerRun: harness.triggerRun, isSubmitting: false };
  },
  useReTick: (options: { onSettledRefresh?: () => Promise<unknown> }) => {
    harness.refreshCallbacks.push(options.onSettledRefresh);
    return { reTick: harness.reTick, isSubmitting: false };
  },
}));

vi.mock("../api/mutations.js", () => ({
  useUpdateIssue: () => ({ mutate: harness.moveToProgress, isPending: false }),
}));

const { IssueReTickAction, IssueRunRow, reTickOffered } = await import("./IssueAgentActions.js");
const { issueKeys } = await import("../api/keys.js");

const SLUG = "acme";
const PROJECT = "223e4567-e89b-12d3-a456-426614174001";
const ISSUE = "123e4567-e89b-12d3-a456-426614174000";
const IN_PROGRESS = "723e4567-e89b-12d3-a456-426614174006";
const run = { id: "run-1", status: "queued" } as AgentRun;
const queued = { queued: true, reason: "active", detail: "one already runs" } as AgentRunQueued;
const granted: ReTickResponse = { granted: true, reason: "exhausted", run_id: "run-2" };

function issueFixture(overrides: Partial<Issue> = {}): Issue {
  return {
    id: ISSUE,
    name: "Fix login",
    state_id: null,
    sort_order: 1,
    completed_at: null,
    estimate_point: null,
    priority: "high",
    sequence_id: 42,
    project_id: PROJECT,
    parent_id: null,
    cycle_id: null,
    module_ids: [],
    label_ids: [],
    assignee_ids: [],
    sub_issues_count: null,
    attachment_count: null,
    link_count: null,
    created_at: "2024-01-02T03:04:05Z",
    updated_at: "2024-02-03T04:05:06Z",
    created_by: null,
    updated_by: null,
    is_draft: false,
    archived_at: null,
    complexity_score: 0,
    agent_executor: null,
    is_synced: false,
    description_html: "<p>Words</p>",
    is_subscribed: false,
    agent_ticker: null,
    agent_status: null,
    relations_summary: { blocked_by: [], blocking: [] },
    has_open_blockers: false,
    ...overrides,
  };
}

function ticker(canReTick: boolean) {
  return {
    enabled: true,
    user_disabled: false,
    used: 2,
    tick_count: 2,
    granted: 2,
    waited: 0,
    max_ticks: 2,
    remaining: 0,
    interval_seconds: 3600,
    next_run_at: null,
    last_tick_at: null,
    disarm_reason: "",
    pending_entry: false,
    can_re_tick: canReTick,
  };
}

function rowProps(
  overrides: Partial<React.ComponentProps<typeof IssueRunRow>> = {}
): React.ComponentProps<typeof IssueRunRow> {
  return {
    workspaceSlug: SLUG,
    workspaceId: "ws-id",
    projectId: PROJECT,
    issueId: ISSUE,
    mode: "extra",
    inProgressStateId: IN_PROGRESS,
    disabled: false,
    ...overrides,
  };
}

function renderRow(props: React.ComponentProps<typeof IssueRunRow> = rowProps()) {
  const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  const invalidate = vi.spyOn(queryClient, "invalidateQueries");
  render(
    <QueryClientProvider client={queryClient}>
      <IssueRunRow {...props} />
    </QueryClientProvider>
  );
  return { invalidate };
}

beforeEach(() => {
  harness.refreshCallbacks = [];
  harness.triggerRun.mockResolvedValue(run);
  harness.reTick.mockResolvedValue(granted);
});

afterEach(() => {
  cleanup();
  harness.triggerRun.mockReset();
  harness.reTick.mockReset();
  harness.moveToProgress.mockReset();
});

describe("reTickOffered", () => {
  it("reads the flag from the status ticker first and the detail fallback second", () => {
    expect(reTickOffered(issueFixture())).toBe(false);
    expect(reTickOffered(issueFixture({ agent_ticker: ticker(true) }))).toBe(true);
    expect(
      reTickOffered(
        issueFixture({
          agent_ticker: ticker(false),
          agent_status: { ticker: ticker(true), active_run: null, latest_run: null, run_count: 0 },
        })
      )
    ).toBe(true);
  });

  it("does not infer a refill from budget counters without the server flag", () => {
    expect(reTickOffered(issueFixture({ agent_ticker: { ...ticker(true), can_re_tick: false } }))).toBe(false);
  });
});

describe("IssueRunRow", () => {
  it("dispatches an extra run without touching the state while an agent runs", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "extra" }));
    const extra = screen.getByTestId("issue-run-ai");
    expect(extra).toHaveTextContent("Start Extra Run");
    expect(extra.className).toContain("bg-(--accent)");
    await user.click(extra);
    expect(harness.triggerRun).toHaveBeenCalledWith({
      workspaceId: "ws-id",
      workspaceSlug: SLUG,
      projectId: PROJECT,
      issueId: ISSUE,
      mode: "run_ai",
    });
    expect(harness.moveToProgress).not.toHaveBeenCalled();
  });

  it("moves the issue to In Progress to start a run", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "start" }));
    expect(screen.getByTestId("issue-run-ai")).toHaveTextContent("Start Run");
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.moveToProgress).toHaveBeenCalledWith({ state_id: IN_PROGRESS });
    expect(harness.triggerRun).not.toHaveBeenCalled();
  });

  it("moves the issue back to In Progress for rework", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "rework" }));
    expect(screen.getByTestId("issue-run-ai")).toHaveTextContent("Rework");
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.moveToProgress).toHaveBeenCalledWith({ state_id: IN_PROGRESS });
    expect(harness.triggerRun).not.toHaveBeenCalled();
  });

  it("stays inert on a read-only surface", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "start", disabled: true }));
    expect(screen.getByTestId("issue-run-ai")).toBeDisabled();
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.triggerRun).not.toHaveBeenCalled();
    expect(harness.moveToProgress).not.toHaveBeenCalled();
  });

  it("stays inert until the workspace id resolves", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "extra", workspaceId: null }));
    expect(screen.getByTestId("issue-run-ai")).toBeDisabled();
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.triggerRun).not.toHaveBeenCalled();
  });

  it("stays inert when the project offers no In Progress state", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "rework", inProgressStateId: null }));
    expect(screen.getByTestId("issue-run-ai")).toBeDisabled();
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.moveToProgress).not.toHaveBeenCalled();
  });

  it("offers the extra run with no state target", async () => {
    const user = userEvent.setup();
    renderRow(rowProps({ mode: "extra", inProgressStateId: null }));
    await user.click(screen.getByTestId("issue-run-ai"));
    expect(harness.triggerRun).toHaveBeenCalledTimes(1);
  });

  it("hands the detail refresh to the dispatch hook", async () => {
    const { invalidate } = renderRow();
    expect(harness.refreshCallbacks).toHaveLength(1);
    await harness.refreshCallbacks[0]?.();
    expect(invalidate).toHaveBeenCalledWith({ queryKey: issueKeys.detail(SLUG, ISSUE) });
  });

  it("stays available after a queued dispatch", async () => {
    harness.triggerRun.mockResolvedValue(queued);
    const user = userEvent.setup();
    renderRow();
    await user.click(screen.getByTestId("issue-run-ai"));
    await waitFor(() => expect(harness.triggerRun).toHaveBeenCalled());
    expect(screen.getByTestId("issue-run-ai")).toBeEnabled();
  });

  it("stays available after a rejected dispatch", async () => {
    let rejectDispatch!: (reason: unknown) => void;
    const pending = new Promise<never>((_resolve, reject) => {
      rejectDispatch = reject;
    });
    // Handled from creation: the mount fires and forgets, so the test owns
    // the rejection and no unhandled rejection escapes the run.
    void pending.catch(() => {});
    harness.triggerRun.mockReturnValue(pending);
    const user = userEvent.setup();
    renderRow();
    await user.click(screen.getByTestId("issue-run-ai"));
    rejectDispatch(new Error("dispatch failed"));
    await expect(pending).rejects.toThrow("dispatch failed");
    expect(harness.triggerRun).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("issue-run-ai")).toBeEnabled();
  });
});

describe("IssueReTickAction", () => {
  function renderReTick(issue: Issue = issueFixture(), disabled = false) {
    const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    render(
      <QueryClientProvider client={queryClient}>
        <IssueReTickAction
          workspaceSlug={SLUG}
          workspaceId="ws-id"
          projectId={PROJECT}
          issue={issue}
          disabled={disabled}
        />
      </QueryClientProvider>
    );
    return { invalidate };
  }

  it("asks for a refill for this issue", async () => {
    const user = userEvent.setup();
    const { invalidate } = renderReTick(issueFixture({ agent_ticker: ticker(true) }));
    await user.click(screen.getByTestId("issue-re-tick"));
    expect(harness.reTick).toHaveBeenCalledWith(ISSUE);
    expect(harness.refreshCallbacks[0]).toBeTypeOf("function");
    await harness.refreshCallbacks[0]?.();
    expect(invalidate).toHaveBeenCalledWith({ queryKey: issueKeys.detail(SLUG, ISSUE) });
  });

  it("renders only when the server flag says a refill is owed", () => {
    renderReTick(issueFixture({ agent_ticker: ticker(false) }));
    expect(screen.queryByTestId("issue-re-tick")).not.toBeInTheDocument();
    cleanup();
    renderReTick(issueFixture({ agent_ticker: ticker(true) }));
    expect(screen.getByTestId("issue-re-tick")).toBeInTheDocument();
  });

  it("does not let a re-tick run while the surface is read-only", async () => {
    const user = userEvent.setup();
    renderReTick(issueFixture({ agent_ticker: ticker(true) }), true);
    await user.click(screen.getByTestId("issue-re-tick"));
    expect(harness.reTick).not.toHaveBeenCalled();
  });

  it("keeps re-tick inert before the workspace id resolves", async () => {
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <IssueReTickAction
          workspaceSlug={SLUG}
          workspaceId={null}
          projectId={PROJECT}
          issue={issueFixture({ agent_ticker: ticker(true) })}
          disabled={false}
        />
      </QueryClientProvider>
    );
    const refill = screen.getByTestId("issue-re-tick");
    expect(refill).toBeDisabled();
    await user.click(refill);
    expect(harness.reTick).not.toHaveBeenCalled();
  });
});

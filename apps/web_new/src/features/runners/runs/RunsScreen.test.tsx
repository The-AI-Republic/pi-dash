// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Runs screen container (NEWFRONT-545). Page navigation replaces history
// and drops page one's query; selection keeps the page; cancel toasts on
// failure; the pane state derives from the detail query.
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { RUN_DETAIL_LOADING_TEXT, RUN_DETAIL_NONE_TEXT, RUN_DETAIL_UNAVAILABLE_TEXT } from "./RunDetail.js";

const navigate = vi.fn(async () => undefined);
const notifyError = vi.fn();
vi.mock("@tanstack/react-router", async (importOriginal) => {
  const original = await importOriginal<typeof import("@tanstack/react-router")>();
  return { ...original, useNavigate: () => navigate };
});
vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return { ...original, notifyError: (title: string, description?: string) => notifyError(title, description) };
});
const areaState = vi.hoisted(() => ({ projectId: null as string | null }));
vi.mock("../area.js", () => ({
  useRunnersArea: () => ({
    scope: { workspaceSlug: "acme", projectId: areaState.projectId },
    workspaceId: "ws-id",
    access: "allowed",
    allowed: true,
    base: "/acme/runners",
    path: (child?: string) => (child === undefined ? "/acme/runners" : `/acme/runners/${child}`),
  }),
}));
const queryMocks = vi.hoisted(() => ({
  useRuns: vi.fn(),
  useRun: vi.fn(),
  useCancelRun: vi.fn(),
  fetchRunTranscript: vi.fn(),
}));
vi.mock("../api/runs.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../api/runs.js")>();
  return { ...original, ...queryMocks };
});

const sessionMocks = vi.hoisted(() => ({ useMe: vi.fn() }));
vi.mock("../../../core/session/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../core/session/index.js")>();
  return { ...original, ...sessionMocks };
});

const runnerMocks = vi.hoisted(() => ({ useRunners: vi.fn() }));
vi.mock("../api/queries.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../api/queries.js")>();
  return { ...original, ...runnerMocks };
});
const machineMocks = vi.hoisted(() => ({ useDevMachines: vi.fn() }));
vi.mock("../api/devMachines.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../api/devMachines.js")>();
  return { ...original, ...machineMocks };
});

const { schedulerBindingHref, RunsScreen } = await import("./RunsScreen.js");

function stubQueries(
  overrides: { list?: Record<string, unknown>; detail?: Record<string, unknown>; cancel?: Record<string, unknown> } = {}
) {
  queryMocks.useRuns.mockReturnValue({
    data: { results: [], count: 0, total_count: 0, total_pages: 1, page: 1, per_page: 30 },
    isPending: false,
    ...overrides.list,
  });
  queryMocks.useRun.mockReturnValue({ data: undefined, isError: false, ...overrides.detail });
  queryMocks.useCancelRun.mockReturnValue({
    mutateAsync: vi.fn(async () => ({})),
    isPending: false,
    ...overrides.cancel,
  });
}

function renderScreen(page = 2, selectedRunId: string | null = null) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RunsScreen search={{ page }} selectedRunId={selectedRunId} />
    </QueryClientProvider>
  );
}

beforeEach(() => {
  navigate.mockClear();
  notifyError.mockClear();
  areaState.projectId = null;
  runnerMocks.useRunners.mockReturnValue({ data: undefined });
  machineMocks.useDevMachines.mockReturnValue({ data: [] });
  sessionMocks.useMe.mockReturnValue({ data: { id: "user-1" } });
  queryMocks.fetchRunTranscript.mockResolvedValue({ state: "runner_offline" });
  stubQueries();
});

afterEach(() => {
  vi.clearAllMocks();
});

describe("schedulerBindingHref", () => {
  it("builds the project scheduler path only when binding and detail resolve", () => {
    expect(
      schedulerBindingHref({
        scheduler_binding: "b-1",
        scheduler_binding_detail: { project: "p-1" },
      } as never)
    ).toBe("/projects/p-1/schedulers/b-1");
    expect(
      schedulerBindingHref({ scheduler_binding: null, scheduler_binding_detail: { project: "p-1" } } as never)
    ).toBeNull();
    expect(schedulerBindingHref({ scheduler_binding: "b-1", scheduler_binding_detail: null } as never)).toBeNull();
  });
});

const PAGE_RESULT = {
  id: "run-1",
  status: "running",
  prompt: "hello",
  started_at: null,
  created_at: "2024-01-01T00:00:00Z",
};

describe("page navigation", () => {
  it("replaces history and keeps later pages in the query", async () => {
    stubQueries({ list: { data: { results: [PAGE_RESULT], total_count: 31, total_pages: 3, page: 2 } } });
    renderScreen(2);
    const next = screen.getByRole("button", { name: "Next" });
    await waitFor(() => expect(next).toBeEnabled());
    next.click();
    expect(navigate).toHaveBeenCalledWith({ href: "/acme/runners/runs?page=3", replace: true });
  });

  it("drops the query on page one", () => {
    stubQueries({ list: { data: { results: [PAGE_RESULT], total_count: 31, total_pages: 2, page: 2 } } });
    renderScreen(2);
    screen.getByRole("button", { name: "Previous" }).click();
    expect(navigate).toHaveBeenCalledWith({ href: "/acme/runners/runs", replace: true });
  });
});

describe("selection", () => {
  it("opens the run and preserves the current page", async () => {
    stubQueries({
      list: {
        data: {
          results: [
            { id: "run-1", status: "running", prompt: "hello", started_at: null, created_at: "2024-01-01T00:00:00Z" },
          ],
          total_count: 1,
          total_pages: 1,
        },
      },
    });
    renderScreen(2);
    screen.getByText("hello").click();
    expect(navigate).toHaveBeenCalledWith({ href: "/acme/runners/runs/run-1?page=2", replace: true });
  });

  it("omits the query when selecting from page one", () => {
    stubQueries({
      list: {
        data: {
          results: [
            { id: "run-1", status: "running", prompt: "hello", started_at: null, created_at: "2024-01-01T00:00:00Z" },
          ],
          total_count: 1,
          total_pages: 1,
        },
      },
    });
    renderScreen(1);
    screen.getByText("hello").click();
    expect(navigate).toHaveBeenCalledWith({ href: "/acme/runners/runs/run-1", replace: true });
  });
});

describe("list load failure", () => {
  it("shows the error state when the runs page fails to load or parse", async () => {
    const { RUNS_EMPTY_TEXT, RUNS_LOAD_FAILED_TEXT } = await import("./RunsList.js");
    const refetch = vi.fn();
    stubQueries({ list: { data: undefined, isPending: false, isError: true, refetch } });
    renderScreen(1);
    expect(screen.getByRole("alert")).toHaveTextContent(RUNS_LOAD_FAILED_TEXT);
    expect(screen.queryByText(RUNS_EMPTY_TEXT)).toBeNull();
    screen.getByRole("button", { name: "Try again" }).click();
    expect(refetch).toHaveBeenCalledTimes(1);
  });

  it("shows the error when a refetch fails over a cached empty page", async () => {
    const { RUNS_EMPTY_TEXT, RUNS_LOAD_FAILED_TEXT } = await import("./RunsList.js");
    const refetch = vi.fn();
    stubQueries({
      list: {
        data: { results: [], count: 0, total_count: 0, total_pages: 1, page: 1, per_page: 30 },
        isPending: false,
        isError: true,
        refetch,
      },
    });
    renderScreen(1);
    expect(screen.getByRole("alert")).toHaveTextContent(RUNS_LOAD_FAILED_TEXT);
    expect(screen.queryByText(RUNS_EMPTY_TEXT)).toBeNull();
    screen.getByRole("button", { name: "Try again" }).click();
    expect(refetch).toHaveBeenCalledTimes(1);
  });

  it("keeps cached rows visible when a refetch fails", () => {
    stubQueries({
      list: {
        data: {
          results: [
            { id: "run-1", status: "running", prompt: "hello", started_at: null, created_at: "2024-01-01T00:00:00Z" },
          ],
          total_count: 1,
          total_pages: 1,
        },
        isPending: false,
        isError: true,
        refetch: vi.fn(),
      },
    });
    renderScreen(1);
    expect(screen.getByText("hello")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not restart a fetch already in flight when Try again is pressed", () => {
    const refetch = vi.fn();
    stubQueries({ list: { data: undefined, isPending: false, isError: true, isFetching: true, refetch } });
    renderScreen(1);
    const retry = screen.getByRole("button", { name: "Retrying…" });
    // The disabled state carries this test: jsdom never fires onClick on
    // a disabled button, so the click below only shows nothing leaks.
    expect(retry).toBeDisabled();
    retry.click();
    expect(refetch).not.toHaveBeenCalled();
  });

  it("keeps the error with a held retry while an uncached page is fetched again", async () => {
    // A real query: with no data, TanStack resets a failed query to
    // pending when the next fetch starts, which clears isError.
    let settle: ((page: unknown) => void) | undefined;
    let calls = 0;
    const queryFn = vi.fn(() => {
      calls += 1;
      if (calls === 1) return Promise.reject(new Error("unavailable"));
      return new Promise((resolve) => {
        settle = resolve;
      });
    });
    queryMocks.useRuns.mockImplementation(() =>
      useQuery({ queryKey: ["runs-retry"], queryFn, retry: false, refetchInterval: false })
    );
    renderScreen(1);
    await waitFor(() => expect(screen.getByRole("button", { name: "Try again" })).toBeEnabled());
    screen.getByRole("button", { name: "Try again" }).click();
    await waitFor(() => expect(queryFn).toHaveBeenCalledTimes(2));
    expect(screen.getByRole("alert")).toHaveTextContent("Could not load runs.");
    expect(screen.getByRole("button", { name: "Retrying…" })).toBeDisabled();
    settle?.({ results: [], count: 0, total_count: 0, total_pages: 1, page: 1, per_page: 30 });
    await waitFor(() => expect(screen.getByTestId("runs-empty")).toBeInTheDocument());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("lets a retry finish the current request rather than cancel it", () => {
    const refetch = vi.fn();
    stubQueries({ list: { data: undefined, isPending: false, isError: true, isFetching: false, refetch } });
    renderScreen(1);
    screen.getByRole("button", { name: "Try again" }).click();
    expect(refetch).toHaveBeenCalledWith({ cancelRefetch: false });
  });
});

describe("detail states", () => {
  it("shows none without a selection", () => {
    renderScreen(1, null);
    expect(screen.getByText(RUN_DETAIL_NONE_TEXT)).toBeInTheDocument();
  });

  it("shows loading while the detail has no data and no error", () => {
    renderScreen(1, "run-1");
    expect(screen.getByText(RUN_DETAIL_LOADING_TEXT)).toBeInTheDocument();
  });

  it("shows unavailable after a failed read", () => {
    stubQueries({ detail: { data: undefined, isError: true } });
    renderScreen(1, "run-1");
    expect(screen.getByText(RUN_DETAIL_UNAVAILABLE_TEXT)).toBeInTheDocument();
  });

  it("shows the loaded run with the scheduler link", () => {
    stubQueries({
      detail: {
        data: {
          id: "11111111-2222-3333-4444-555555555555",
          status: "running",
          executor_kind: "local_runner",
          prompt: "p",
          error: "",
          error_diagnostic: null,
          done_payload: null,
          tool_plan: {},
          tool_calls: [],
          events: [],
          scheduler_binding: "b-1",
          scheduler_binding_detail: { project: "p-1", scheduler_name: "Nightly" },
        },
      },
    });
    renderScreen(1, "11111111-2222-3333-4444-555555555555");
    expect(screen.getByTestId("run-detail")).toBeInTheDocument();
    expect(screen.getByTestId("run-scheduler-link")).toHaveAttribute("href", "/acme/projects/p-1/schedulers/b-1");
  });

  it("labels a run on an Open Dash Agent by its machine", () => {
    runnerMocks.useRunners.mockReturnValue({
      data: [
        {
          id: "r-engine",
          name: "builtin-x",
          provisioning: "desktop_bundled",
          dev_machine_detail: { id: "m-1", label: "Work laptop", host_label: "rich-mbp" },
        },
      ],
    });
    stubQueries({
      detail: {
        data: {
          id: "11111111-2222-3333-4444-555555555555",
          status: "running",
          executor_kind: "local_runner",
          runner: "r-engine",
          prompt: "p",
          error: "",
          error_diagnostic: null,
          done_payload: null,
          tool_plan: {},
          tool_calls: [],
          events: [],
          scheduler_binding: null,
          scheduler_binding_detail: null,
        },
      },
    });
    renderScreen(1, "11111111-2222-3333-4444-555555555555");
    expect(screen.getByTestId("run-executor")).toHaveTextContent("Open Dash Agent · Work laptop");
  });
});

describe("cancel failure", () => {
  it("toasts the failure", async () => {
    const mutateAsync = vi.fn(async () => {
      throw new Error("nope");
    });
    stubQueries({
      detail: {
        data: {
          id: "11111111-2222-3333-4444-555555555555",
          status: "running",
          executor_kind: "local_runner",
          prompt: "p",
          error: "",
          error_diagnostic: null,
          done_payload: null,
          tool_plan: {},
          tool_calls: [],
          events: [],
          scheduler_binding: null,
          scheduler_binding_detail: null,
        },
      },
      cancel: { mutateAsync, isPending: false },
    });
    renderScreen(1, "11111111-2222-3333-4444-555555555555");
    screen.getByTestId("run-cancel").click();
    const confirm = await screen.findByTestId("run-cancel-confirm");
    confirm.click();
    expect(mutateAsync).toHaveBeenCalledWith({ runId: "11111111-2222-3333-4444-555555555555", reason: "user" });
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith("Couldn't cancel run", "The run is still active. Try again.")
    );
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });
});

describe("cancel success", () => {
  it("closes the confirmation after the server accepts", async () => {
    const mutateAsync = vi.fn(async () => ({}));
    stubQueries({
      detail: {
        data: {
          id: "11111111-2222-3333-4444-555555555555",
          status: "running",
          executor_kind: "local_runner",
          prompt: "p",
          error: "",
          error_diagnostic: null,
          done_payload: null,
          tool_plan: {},
          tool_calls: [],
          events: [],
          scheduler_binding: null,
          scheduler_binding_detail: null,
        },
      },
      cancel: { mutateAsync, isPending: false },
    });
    renderScreen(1, "11111111-2222-3333-4444-555555555555");
    screen.getByTestId("run-cancel").click();
    const confirm = await screen.findByTestId("run-cancel-confirm");
    confirm.click();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(mutateAsync).toHaveBeenCalledWith({ runId: "11111111-2222-3333-4444-555555555555", reason: "user" });
  });
});

describe("transcript access", () => {
  const RUN_ROW = {
    id: "run-1",
    status: "completed",
    prompt: "hello",
    started_at: null,
    created_at: "2024-01-01T00:00:00Z",
    executor_kind: "local_runner",
    error: "",
    error_diagnostic: null,
    done_payload: null,
    tool_plan: {},
    tool_calls: [],
    events: [],
    scheduler_binding: null,
    scheduler_binding_detail: null,
    runner: "runner-1",
  };

  it("hides the transcript button for a non-owner", () => {
    runnerMocks.useRunners.mockReturnValue({
      data: [{ id: "runner-1", owner: "someone-else" }],
    });
    stubQueries({
      detail: { data: { ...RUN_ROW, runner: "runner-1" } },
    });
    renderScreen(1, "run-1");
    expect(screen.queryByTestId("run-view-transcript")).toBeNull();
  });

  it("shows the button for the runner owner and renders the fetched transcript", async () => {
    runnerMocks.useRunners.mockReturnValue({
      data: [{ id: "runner-1", owner: "user-1" }],
    });
    queryMocks.fetchRunTranscript.mockResolvedValue({
      state: "available",
      truncated: false,
      entries: [
        {
          kind: "codex_event",
          method: "item/completed",
          params: { item: { id: "i1", type: "agentMessage", text: "done" } },
        },
      ],
    });
    stubQueries({
      detail: { data: { ...RUN_ROW, runner: "runner-1" } },
    });
    renderScreen(1, "run-1");
    screen.getByTestId("run-view-transcript").click();
    await waitFor(() => expect(queryMocks.fetchRunTranscript).toHaveBeenCalledWith("run-1"));
    await waitFor(() => expect(screen.getByTestId("transcript-block-prose")).toHaveTextContent("done"));
  });

  it("uses the workspace-wide runner list on a project route", () => {
    areaState.projectId = "proj-1";
    runnerMocks.useRunners.mockImplementation((_slug: string, _ws: string, projectId: string | null) =>
      projectId === null ? { data: [{ id: "runner-1", owner: "user-1", dev_machine: null }] } : { data: undefined }
    );
    stubQueries({
      detail: { data: { ...RUN_ROW, runner: "runner-1" } },
    });
    renderScreen(1, "run-1");
    expect(screen.getByTestId("run-view-transcript")).toBeInTheDocument();
  });

  it("hides the button when the attached dev machine is not the caller's", () => {
    runnerMocks.useRunners.mockReturnValue({
      data: [{ id: "runner-1", owner: "user-1", dev_machine: "m-1" }],
    });
    machineMocks.useDevMachines.mockReturnValue({ data: [{ id: "m-2" }] });
    stubQueries({
      detail: { data: { ...RUN_ROW, runner: "runner-1" } },
    });
    renderScreen(1, "run-1");
    expect(screen.queryByTestId("run-view-transcript")).toBeNull();
  });

  it("shows the button when the caller owns the attached dev machine", () => {
    runnerMocks.useRunners.mockReturnValue({
      data: [{ id: "runner-1", owner: "user-1", dev_machine: "m-1" }],
    });
    machineMocks.useDevMachines.mockReturnValue({ data: [{ id: "m-1" }] });
    stubQueries({
      detail: { data: { ...RUN_ROW, runner: "runner-1" } },
    });
    renderScreen(1, "run-1");
    expect(screen.getByTestId("run-view-transcript")).toBeInTheDocument();
  });

  it("ignores a transcript reply that arrives after another run is selected", async () => {
    let resolveTranscript: (value: unknown) => void = () => undefined;
    queryMocks.fetchRunTranscript.mockReturnValue(
      new Promise((resolve) => {
        resolveTranscript = resolve;
      })
    );
    runnerMocks.useRunners.mockReturnValue({
      data: [{ id: "runner-1", owner: "user-1" }],
    });
    stubQueries({
      detail: { data: { ...RUN_ROW, id: "run-1", runner: "runner-1" } },
    });
    const client = new QueryClient();
    const view = render(
      <QueryClientProvider client={client}>
        <RunsScreen search={{ page: 1 }} selectedRunId="run-1" />
      </QueryClientProvider>
    );
    screen.getByTestId("run-view-transcript").click();
    await waitFor(() => expect(queryMocks.fetchRunTranscript).toHaveBeenCalledWith("run-1"));
    stubQueries({
      detail: { data: { ...RUN_ROW, id: "run-2", prompt: "second", runner: "runner-1" } },
    });
    view.rerender(
      <QueryClientProvider client={client}>
        <RunsScreen search={{ page: 1 }} selectedRunId="run-2" />
      </QueryClientProvider>
    );
    await act(async () => {
      resolveTranscript({
        state: "available",
        truncated: false,
        entries: [
          {
            kind: "codex_event",
            method: "item/completed",
            params: { item: { id: "i1", type: "agentMessage", text: "first run reply" } },
          },
        ],
      });
      await Promise.resolve();
    });
    expect(screen.queryByText("first run reply")).toBeNull();
    expect(screen.queryByTestId("transcript-block-prose")).toBeNull();
  });
});

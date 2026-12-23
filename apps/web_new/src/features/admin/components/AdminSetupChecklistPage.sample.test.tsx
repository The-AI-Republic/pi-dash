// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The sample step against an in-memory stand-in for the server. The
// workspace, project and default pod already exist, so the checklist
// opens at the sample. The stand-in keeps the server's sample rules: one
// sample issue per project; a repeated start on the same runner answers
// the run in flight or the one that passed; a start while the sample runs
// on another runner is refused (409 sample_running_elsewhere); any other
// start adds a run. A failed run carries the runner's reason in
// `failure_reason` (the run's `error_code` stays empty), like the real
// run detail. A "reload" mounts the page again with an empty query cache.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { AgentRun, Pod, Project, Runner, Workspace } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Outcome = "pass" | "verification_failed" | "rejected" | "unaccepted" | "stay_running" | "blocked";

interface FakeRun {
  id: string;
  runner: string;
  status: AgentRun["status"];
  failure_reason: string;
  done_payload: Record<string, unknown> | null;
  accepted: boolean;
}

interface FakeServer {
  runners: Runner[];
  issueStateId: string;
  runs: FakeRun[];
  starts: number;
  /** What the next run settles to when it is read. */
  outcome: Outcome;
  /** When set, the next start is refused with this code. */
  refuseNext: string | null;
  /** When set, a start waits for this before it answers. */
  holdStart: Promise<void> | null;
}

const server = vi.hoisted<{ current: FakeServer | null }>(() => ({ current: null }));

function state(): FakeServer {
  if (server.current === null) throw new Error("fake server not set up");
  return server.current;
}

const { WORKSPACE_ID, PROJECT_ID, ISSUE_ID, TODO_STATE, DONE_STATE, SHA, RESULT } = vi.hoisted(() => {
  const sha = "3f0c2b6c1f9e0a0d5c8b7a6e5d4c3b2a1f0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c";
  return {
    WORKSPACE_ID: "00000000-0000-4000-8000-0000000000a1",
    PROJECT_ID: "00000000-0000-4000-8000-0000000000b1",
    ISSUE_ID: "00000000-0000-4000-8000-0000000000c1",
    TODO_STATE: "00000000-0000-4000-8000-0000000000d1",
    DONE_STATE: "00000000-0000-4000-8000-0000000000d2",
    SHA: sha,
    RESULT: { file_name: "hello-pidash.txt", content: "Hello from Open Dash!", sha256: sha, verified: true },
  };
});

function fakeRunner(name: string, status: Runner["status"] = "online"): Runner {
  return { id: `runner-${name}`, name, status, revoked_at: null, paused_at: null } as Runner;
}

function asRun(row: FakeRun): AgentRun {
  return {
    id: row.id,
    status: row.status,
    runner: row.runner,
    work_item: ISSUE_ID,
    error: "",
    error_code: "",
    failure_reason: row.failure_reason,
    done_payload: row.done_payload,
  } as AgentRun;
}

/** Settle a run the way the runner and server would for `outcome`. */
function settle(fake: FakeServer, row: FakeRun): void {
  if (row.status !== "assigned") return;
  switch (fake.outcome) {
    case "stay_running":
      row.status = "running";
      return;
    case "pass":
      row.status = "completed";
      row.done_payload = { sample_result: RESULT };
      row.accepted = true;
      fake.issueStateId = DONE_STATE;
      return;
    case "unaccepted":
      // The runner verified the file, but its report fails the server's
      // own check (the checksum does not match the content).
      row.status = "completed";
      row.done_payload = { sample_result: { ...RESULT, sha256: "0".repeat(64) } };
      return;
    case "verification_failed":
      row.status = "failed";
      row.failure_reason = "sample_verification_failed";
      return;
    case "rejected":
      row.status = "failed";
      row.failure_reason = "sample_rejected";
      return;
    case "blocked":
      row.status = "blocked";
      return;
  }
}

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@open-dash/api-client")>();
  const workspace: Workspace = {
    id: WORKSPACE_ID,
    name: "Acme",
    slug: "acme",
    logo_url: null,
    total_members: 1,
    role: 20,
  };
  const project = {
    id: PROJECT_ID,
    name: "Demo",
    identifier: "DEMO",
    archived_at: null,
    member_role: 20,
    created_at: "2026-01-01T00:00:00Z",
  } as Project;
  const pod = { id: "pod-1", name: "DEMO_default", is_default: true, project: PROJECT_ID } as Pod;
  return {
    ...actual,
    listWorkspaces: vi.fn(async () => [workspace]),
    listProjects: vi.fn(async () => [project]),
    listPods: vi.fn(async () => [pod]),
    listRunners: vi.fn(async (_client: unknown, workspaceId: string, scope: { projectId?: string }) => {
      if (workspaceId !== WORKSPACE_ID || scope.projectId !== PROJECT_ID) throw new Error("wrong runner scope");
      return structuredClone(state().runners);
    }),
    startRunnerSample: vi.fn(async (_client: unknown, runnerId: string) => {
      const fake = state();
      if (fake.holdStart !== null) await fake.holdStart;
      if (fake.refuseNext !== null) {
        const code = fake.refuseNext;
        fake.refuseNext = null;
        throw new actual.ApiError({ status: 409, code, message: code, body: { error: code, code } });
      }
      if (!fake.runners.some((row) => row.id === runnerId)) throw new Error("unknown runner");
      const final = new Set(["completed", "failed", "cancelled", "refused", "blocked"]);
      const inFlight = fake.runs.find((row) => !final.has(row.status));
      if (inFlight !== undefined && inFlight.runner !== runnerId) {
        const code = "sample_running_elsewhere";
        throw new actual.ApiError({ status: 409, code, message: code, body: { error: code, code } });
      }
      const reusable =
        inFlight ?? fake.runs.find((row) => row.runner === runnerId && row.status === "completed" && row.accepted);
      const issue = { id: ISSUE_ID, project_id: PROJECT_ID, sequence_id: 1, name: "Sample ticket" };
      if (reusable !== undefined) return { created: false, issue, run: asRun(reusable) };
      fake.issueStateId = TODO_STATE;
      fake.starts += 1;
      const row: FakeRun = {
        id: `00000000-0000-4000-8000-${String(fake.starts).padStart(12, "0")}`,
        runner: runnerId,
        status: "assigned",
        failure_reason: "",
        done_payload: null,
        accepted: false,
      };
      fake.runs.unshift(row);
      return { created: true, issue, run: asRun(row) };
    }),
    getRun: vi.fn(async (_client: unknown, runId: string) => {
      const fake = state();
      const row = fake.runs.find((candidate) => candidate.id === runId);
      if (row === undefined) throw new Error("unknown run");
      settle(fake, row);
      return asRun(row);
    }),
    listRuns: vi.fn(async (_client: unknown, query: { workspaceId?: string; projectId?: string }) => {
      if (query.workspaceId !== WORKSPACE_ID || query.projectId !== PROJECT_ID) throw new Error("wrong run scope");
      const results = state().runs.map(asRun);
      return { results, count: results.length, total_count: results.length, total_pages: 1, page: 1, per_page: 200 };
    }),
    getIssue: vi.fn(async () => ({ id: ISSUE_ID, sequence_id: 1, state_id: state().issueStateId })),
    listStates: vi.fn(async () => [
      { id: TODO_STATE, group: "unstarted" },
      { id: DONE_STATE, group: "completed" },
    ]),
  };
});

vi.mock("../setupSampleApi.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../setupSampleApi.js")>();
  const { useQuery } = await import("@tanstack/react-query");
  const { getAppClient } = await import("../../../core/api/client.js");
  // Keep the unaccepted case quick: no wait between issue-state reads.
  return {
    ...actual,
    useSampleIssueState: (...args: Parameters<typeof actual.useSampleIssueState>) =>
      useQuery({ ...actual.sampleIssueStateQueryOptions(getAppClient(), ...args), retryDelay: 0 }),
  };
});

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { resetSetupSingleFlight } from "../setupChecklistApi.js";
import { AdminSetupChecklistPage } from "./AdminSetupChecklistPage.js";

function freshServer(): FakeServer {
  return {
    runners: [fakeRunner("laptop")],
    issueStateId: TODO_STATE,
    runs: [],
    starts: 0,
    outcome: "pass",
    refuseNext: null,
    holdStart: null,
  };
}

function load(): void {
  cleanup();
  resetSetupSingleFlight();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <AdminSetupChecklistPage />
    </QueryClientProvider>
  );
}

function sampleStep(): HTMLElement {
  const node = document.querySelector<HTMLElement>('[data-setup-step="sample"]');
  if (node === null) throw new Error("sample step not rendered");
  return node;
}

/** The sample step once the snapshot read has rendered the steps. */
async function findSampleStep(): Promise<HTMLElement> {
  return waitFor(() => sampleStep());
}

async function runButton(name: string | RegExp = "Run the sample"): Promise<HTMLElement> {
  return within(await findSampleStep()).findByRole("button", { name });
}

beforeEach(() => {
  vi.clearAllMocks();
  server.current = freshServer();
  createAppClient("https://api.test", () => Promise.reject(new Error("unexpected raw request")));
});

afterEach(() => {
  cleanup();
  resetAppClient();
  server.current = null;
});

describe("AdminSetupChecklistPage sample step", () => {
  it("runs the sample once, shows the verified content and sha256, and completes the checklist", async () => {
    load();
    await waitFor(() => expect(sampleStep().dataset.status).toBe("current"));
    expect(await within(sampleStep()).findByTestId("setup-sample-boundary")).toHaveTextContent(
      /not a security boundary/
    );
    expect(screen.queryByText(/setup checklist is complete/i)).toBeNull();

    const button = await runButton();
    fireEvent.click(button);
    fireEvent.click(button);
    const { startRunnerSample } = await import("@open-dash/api-client");
    expect(vi.mocked(startRunnerSample)).toHaveBeenCalledTimes(1);

    const verified = await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(verified).toHaveTextContent("Hello from Open Dash!");
    expect(verified).toHaveTextContent(SHA);
    expect(verified).toHaveTextContent("DEMO-1 is done");
    await waitFor(() => expect(sampleStep().dataset.status).toBe("done"));
    expect(screen.getByText(/setup checklist is complete/i)).toBeInTheDocument();
    expect(state().starts).toBe(1);
  });

  it("after a reload shows the sample that already passed without starting anything", async () => {
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");

    load();
    await within(await findSampleStep()).findByTestId("setup-sample-verified");
    await waitFor(() => expect(sampleStep().dataset.status).toBe("done"));
    const { startRunnerSample } = await import("@open-dash/api-client");
    expect(vi.mocked(startRunnerSample)).toHaveBeenCalledTimes(1);
    expect(state().starts).toBe(1);
  });

  it("a start while the run is still going rejoins it instead of starting another", async () => {
    state().outcome = "stay_running";
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByText(/DEMO-1 is running/);

    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByText(/DEMO-1 is running/);
    expect(state().starts).toBe(1);
    expect(sampleStep().dataset.status).toBe("current");
  });

  it("explains a failed check and runs again on request", async () => {
    state().outcome = "verification_failed";
    load();
    fireEvent.click(await runButton());
    const failed = await within(sampleStep()).findByTestId("setup-sample-failed");
    expect(failed).toHaveTextContent(/did not find the expected file/);
    expect(sampleStep().dataset.status).toBe("current");

    state().outcome = "pass";
    fireEvent.click(await runButton("Run it again on laptop"));
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(state().starts).toBe(2);
  });

  it("reads progress again only when asked, then shows the verified result", async () => {
    state().outcome = "stay_running";
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByText(/DEMO-1 is running/);
    const { getRun } = await import("@open-dash/api-client");
    const reads = vi.mocked(getRun).mock.calls.length;

    const row = state().runs[0];
    if (row === undefined) throw new Error("no run");
    row.status = "completed";
    row.done_payload = { sample_result: RESULT };
    row.accepted = true;
    state().issueStateId = DONE_STATE;
    expect(vi.mocked(getRun).mock.calls.length).toBe(reads);
    fireEvent.click(await runButton("Check progress"));
    await within(sampleStep()).findByTestId("setup-sample-verified");
  });

  it("treats a blocked run as finished and offers another run", async () => {
    state().outcome = "blocked";
    load();
    fireEvent.click(await runButton());
    expect(await within(sampleStep()).findByTestId("setup-sample-failed")).toHaveTextContent(/blocked/);
    state().outcome = "pass";
    fireEvent.click(await runButton("Run it again on laptop"));
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(state().starts).toBe(2);
  });

  it("says why it cannot run again when no connected runner is left", async () => {
    state().outcome = "verification_failed";
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-failed");
    // The runner stopped since the list was read: the server refuses the
    // start, and the step reads the runners again.
    state().runners = [fakeRunner("laptop", "offline")];
    state().refuseNext = "runner_offline";
    fireEvent.click(await runButton("Run it again on laptop"));
    const failed = await within(sampleStep()).findByTestId("setup-sample-failed");
    await within(failed).findByText(/No runner in this project is connected/);
    expect(within(failed).queryByRole("button", { name: /Run it again/ })).toBeNull();
    state().runners = [fakeRunner("laptop")];
    fireEvent.click(within(failed).getByRole("button", { name: "Check again" }));
    await within(sampleStep()).findByRole("button", { name: "Run it again on laptop" });
  });

  it("shows a passed sample after a reload even when no runner is connected any more", async () => {
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");

    state().runners = [fakeRunner("laptop", "offline")];
    load();
    const verified = await within(await findSampleStep()).findByTestId("setup-sample-verified");
    expect(verified).toHaveTextContent(SHA);
    await waitFor(() => expect(sampleStep().dataset.status).toBe("done"));
    expect(screen.getByText(/setup checklist is complete/i)).toBeInTheDocument();
    expect(state().starts).toBe(1);
  });

  it("explains a start refused because the sample runs on another runner", async () => {
    state().outcome = "stay_running";
    state().runners = [fakeRunner("alpha"), fakeRunner("beta")];
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByText(/DEMO-1 is running/);

    load();
    fireEvent.change(await within(await findSampleStep()).findByLabelText("Runner"), {
      target: { value: "runner-beta" },
    });
    fireEvent.click(await runButton());
    expect(await within(sampleStep()).findByRole("alert")).toHaveTextContent(/already running on another runner/);
    expect(state().starts).toBe(1);
  });

  it("explains a sample the runner refused (unsupported agent or version)", async () => {
    state().outcome = "rejected";
    load();
    fireEvent.click(await runButton());
    expect(await within(sampleStep()).findByTestId("setup-sample-failed")).toHaveTextContent(/supported version/);
  });

  it("does not call a completed run verified when the server did not accept its result", async () => {
    state().outcome = "unaccepted";
    load();
    fireEvent.click(await runButton());
    expect(await within(sampleStep()).findByTestId("setup-sample-failed")).toHaveTextContent(/was not accepted/);
    expect(sampleStep().dataset.status).toBe("current");
    expect(screen.queryByText(/setup checklist is complete/i)).toBeNull();
  });

  it("reads an unaccepted result again on request and shows it once the server accepts it", async () => {
    state().outcome = "unaccepted";
    load();
    fireEvent.click(await runButton());
    const step = sampleStep();
    expect(await within(step).findByTestId("setup-sample-failed")).toHaveTextContent(/was not accepted/);
    // The server moved the issue after the reads gave up.
    state().issueStateId = DONE_STATE;
    fireEvent.click(within(step).getByRole("button", { name: /check the result again/i }));
    expect(await within(step).findByTestId("setup-sample-verified")).toBeInTheDocument();
  });

  it("shows a refused start and starts nothing", async () => {
    state().refuseNext = "runner_offline";
    load();
    fireEvent.click(await runButton());
    expect(await within(sampleStep()).findByRole("alert")).toHaveTextContent(/not connected/);
    expect(state().starts).toBe(0);
  });

  it("asks for a runner when none in the project is connected, and finds one on recheck", async () => {
    state().runners = [fakeRunner("asleep", "offline")];
    load();
    await within(await findSampleStep()).findByText(/No runner in this project is connected/);
    state().runners = [fakeRunner("asleep", "offline"), fakeRunner("laptop")];
    fireEvent.click(await runButton("Check again"));
    expect(await within(sampleStep()).findByText("Runs on laptop.")).toBeInTheDocument();
  });

  it("lets the admin pick the runner when several are connected", async () => {
    state().runners = [fakeRunner("beta"), fakeRunner("alpha")];
    load();
    const select = await within(await findSampleStep()).findByLabelText("Runner");
    expect((select as HTMLSelectElement).value).toBe("runner-alpha");
    fireEvent.change(select, { target: { value: "runner-beta" } });
    const { startRunnerSample } = await import("@open-dash/api-client");
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(vi.mocked(startRunnerSample)).toHaveBeenLastCalledWith(expect.anything(), "runner-beta");
  });

  it("keeps showing a passed sample after the admin switches runner", async () => {
    state().runners = [fakeRunner("beta"), fakeRunner("alpha")];
    load();
    const select = await within(await findSampleStep()).findByLabelText("Runner");
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");
    fireEvent.change(select, { target: { value: "runner-beta" } });
    expect(await within(sampleStep()).findByTestId("setup-sample-verified")).toBeInTheDocument();
    expect(within(sampleStep()).queryByRole("button", { name: /run the sample/i })).toBeNull();
    expect(state().starts).toBe(1);
  });

  it("keeps the runner fixed while a start is in flight", async () => {
    state().runners = [fakeRunner("beta"), fakeRunner("alpha")];
    let release = (): void => {};
    state().holdStart = new Promise<void>((resolve) => {
      release = resolve;
    });
    load();
    const select = await within(await findSampleStep()).findByLabelText("Runner");
    fireEvent.click(await runButton());
    await waitFor(() => expect(select).toBeDisabled());
    release();
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(select).not.toBeDisabled();
    expect(state().starts).toBe(1);
  });
});

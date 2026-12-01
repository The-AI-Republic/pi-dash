// @vitest-environment jsdom
// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The sample step against an in-memory stand-in for the server. The
// workspace, project and default pod already exist, so the checklist
// opens at the sample. The stand-in keeps the server's sample rules: one
// sample issue per project, a repeated start answers the run in flight
// or the one that passed, and only a start after a failure adds a run.
// A "reload" mounts the page again with an empty query cache.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { AgentRun, Pod, Project, Runner, Workspace } from "@pidash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Outcome = "pass" | "verification_failed" | "rejected" | "unaccepted" | "stay_running";

interface FakeRun {
  id: string;
  status: AgentRun["status"];
  error_code: string;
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
    RESULT: { file_name: "hello-pidash.txt", content: "Hello from Pi Dash!", sha256: sha, verified: true },
  };
});

function fakeRunner(name: string, status: Runner["status"] = "online"): Runner {
  return { id: `runner-${name}`, name, status, revoked_at: null, paused_at: null } as Runner;
}

function asRun(row: FakeRun): AgentRun {
  return {
    id: row.id,
    status: row.status,
    error: "",
    error_code: row.error_code,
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
      row.status = "completed";
      row.done_payload = { sample_result: { ...RESULT, content: "something else" } };
      return;
    case "verification_failed":
      row.status = "failed";
      row.error_code = "sample_verification_failed";
      return;
    case "rejected":
      row.status = "failed";
      row.error_code = "sample_rejected";
      return;
  }
}

vi.mock("@pidash/api-client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@pidash/api-client")>();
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
      if (fake.refuseNext !== null) {
        const code = fake.refuseNext;
        fake.refuseNext = null;
        throw new actual.ApiError({ status: 409, code, message: code, body: { error: code, code } });
      }
      if (!fake.runners.some((row) => row.id === runnerId)) throw new Error("unknown runner");
      const final = new Set(["completed", "failed", "cancelled", "refused"]);
      const reusable =
        fake.runs.find((row) => !final.has(row.status)) ??
        fake.runs.find((row) => row.status === "completed" && row.accepted);
      const issue = { id: ISSUE_ID, project_id: PROJECT_ID, sequence_id: 1, name: "Sample ticket" };
      if (reusable !== undefined) return { created: false, issue, run: asRun(reusable) };
      fake.starts += 1;
      const row: FakeRun = {
        id: `00000000-0000-4000-8000-${String(fake.starts).padStart(12, "0")}`,
        status: "assigned",
        error_code: "",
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
    getIssue: vi.fn(async () => ({ id: ISSUE_ID, state_id: state().issueStateId })),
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

    const verified = await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(verified).toHaveTextContent("Hello from Pi Dash!");
    expect(verified).toHaveTextContent(SHA);
    expect(verified).toHaveTextContent("DEMO-1 is done");
    await waitFor(() => expect(sampleStep().dataset.status).toBe("done"));
    expect(screen.getByText(/setup checklist is complete/i)).toBeInTheDocument();
    expect(state().starts).toBe(1);
  });

  it("a start after a reload shows the run that already passed instead of running it again", async () => {
    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");

    load();
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");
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
    fireEvent.click(await runButton("Run it again"));
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(state().starts).toBe(2);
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
    const { startRunnerSample } = await import("@pidash/api-client");
    fireEvent.click(await runButton());
    await within(sampleStep()).findByTestId("setup-sample-verified");
    expect(vi.mocked(startRunnerSample)).toHaveBeenLastCalledWith(expect.anything(), "runner-beta");
  });
});

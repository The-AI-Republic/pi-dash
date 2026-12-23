// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The checklist runs against an in-memory stand-in for the server. A
// "reload" unmounts the page and mounts it again with an empty query
// cache, so only what the server holds carries over, as in a browser.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { Pod, Project, Workspace } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

interface FakeServer {
  workspaces: Workspace[];
  projects: Map<string, Project[]>;
  pods: Pod[];
  creates: { workspace: number; project: number; pod: number };
  /** When set, the next workspace create lands but its answer is lost. */
  dropNextWorkspaceAnswer: boolean;
  /** When set, the next project create lands but its answer is lost. */
  dropNextProjectAnswer: boolean;
  /** When set, a new project gets no default pod yet. */
  delayDefaultPod: boolean;
}

const server = vi.hoisted<{ current: FakeServer | null }>(() => ({ current: null }));

function state(): FakeServer {
  if (server.current === null) throw new Error("fake server not set up");
  return server.current;
}

let nextId = 1;
function uuid(): string {
  const n = String(nextId++).padStart(12, "0");
  return `00000000-0000-4000-8000-${n}`;
}

function addDefaultPod(fake: FakeServer, row: Project): void {
  fake.creates.pod += 1;
  fake.pods.push({
    id: uuid(),
    name: `${row.identifier}_default`,
    description: "",
    is_default: true,
    workspace: row.workspace,
    project: row.id,
    project_identifier: row.identifier,
    created_by: null,
    runner_count: 0,
    created_at: row.created_at,
    updated_at: row.created_at,
  });
}

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@open-dash/api-client")>();
  const lost = (): Error => new Error("network: answer lost");
  return {
    ...actual,
    listWorkspaces: vi.fn(async () => structuredClone(state().workspaces)),
    checkInstanceWorkspaceSlug: vi.fn(async (_client: unknown, slug: string) => ({
      status: !state().workspaces.some((row) => row.slug === slug),
    })),
    createInstanceWorkspace: vi.fn(async (_client: unknown, input: { name: string; slug: string }) => {
      const fake = state();
      if (fake.workspaces.some((row) => row.slug === input.slug)) throw new Error("slug taken");
      fake.creates.workspace += 1;
      const row: Workspace = {
        id: uuid(),
        name: input.name,
        slug: input.slug,
        logo_url: null,
        total_members: 1,
        role: 20,
      };
      fake.workspaces.push(row);
      fake.projects.set(row.slug, []);
      if (fake.dropNextWorkspaceAnswer) {
        fake.dropNextWorkspaceAnswer = false;
        throw lost();
      }
      return { ...row };
    }),
    listProjects: vi.fn(async (_client: unknown, slug: string) => structuredClone(state().projects.get(slug) ?? [])),
    createProject: vi.fn(async (_client: unknown, slug: string, input: { name: string; identifier: string }) => {
      const fake = state();
      const rows = fake.projects.get(slug) ?? [];
      if (rows.some((row) => row.identifier === input.identifier)) throw new Error("identifier taken");
      fake.creates.project += 1;
      const workspaceRow = fake.workspaces.find((row) => row.slug === slug);
      const now = new Date(Date.UTC(2026, 0, 1, 0, 0, fake.creates.project)).toISOString();
      const row = {
        id: uuid(),
        name: input.name,
        identifier: input.identifier,
        sort_order: null,
        logo_props: {},
        member_role: 20,
        intake_count: 0,
        archived_at: null,
        workspace: workspaceRow?.id ?? uuid(),
        cycle_view: true,
        issue_views_view: true,
        module_view: true,
        page_view: true,
        inbox_view: false,
        is_default: false,
        guest_view_all_features: false,
        project_lead: null,
        network: 2,
        created_at: now,
        updated_at: now,
        created_by: null,
        updated_by: null,
      } satisfies Project;
      rows.push(row);
      fake.projects.set(slug, rows);
      if (!fake.delayDefaultPod) addDefaultPod(fake, row);
      if (fake.dropNextProjectAnswer) {
        fake.dropNextProjectAnswer = false;
        throw lost();
      }
      return { ...row };
    }),
    listPods: vi.fn(async (_client: unknown, scope: { projectId?: string }) =>
      structuredClone(state().pods.filter((row) => row.project === scope.projectId))
    ),
    createPod: vi.fn(async () => {
      throw new Error("the checklist must never create a pod");
    }),
  };
});

vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return { ...actual, notifyError: vi.fn(), notifySuccess: vi.fn() };
});

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { resetSetupSingleFlight } from "../setupChecklistApi.js";
import { AdminSetupChecklistPage } from "./AdminSetupChecklistPage.js";

function freshServer(): FakeServer {
  return {
    workspaces: [],
    projects: new Map(),
    pods: [],
    creates: { workspace: 0, project: 0, pod: 0 },
    dropNextWorkspaceAnswer: false,
    dropNextProjectAnswer: false,
    delayDefaultPod: false,
  };
}

/** Mount the page as a fresh page load: a new, empty query cache. */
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

function step(id: string): HTMLElement {
  const node = document.querySelector<HTMLElement>(`[data-setup-step="${id}"]`);
  if (node === null) throw new Error(`step ${id} not rendered`);
  return node;
}

async function waitForCurrent(id: string): Promise<void> {
  await waitFor(() => expect(step(id).dataset.status).toBe("current"));
}

function fillWorkspace(name: string): void {
  const scope = within(step("workspace"));
  fireEvent.change(scope.getByLabelText("Workspace name"), { target: { value: name } });
}

function fillProject(name: string): void {
  const scope = within(step("project"));
  fireEvent.change(scope.getByLabelText("Project name"), { target: { value: name } });
}

function submit(id: string): void {
  const form = step(id).querySelector("form");
  if (form === null) throw new Error(`step ${id} has no form`);
  fireEvent.submit(form);
}

beforeEach(() => {
  nextId = 1;
  server.current = freshServer();
  createAppClient("https://api.test", () => Promise.reject(new Error("unexpected raw request")));
});

afterEach(() => {
  cleanup();
  resetAppClient();
  server.current = null;
});

describe("AdminSetupChecklistPage", () => {
  it("walks a fresh instance through workspace, project and the default pod", async () => {
    load();
    await waitForCurrent("workspace");
    fillWorkspace("Acme");
    submit("workspace");
    await waitForCurrent("project");
    fillProject("Demo");
    submit("project");
    await waitFor(() => expect(step("pod").dataset.status).toBe("done"));
    // The sample is the last step; the checklist is complete only once it
    // passes (AdminSetupChecklistPage.sample.test.tsx).
    expect(step("sample").dataset.status).toBe("current");
    expect(screen.queryByText(/setup checklist is complete/i)).toBeNull();
    expect(state().creates).toEqual({ workspace: 1, project: 1, pod: 1 });
  });

  it("reload and resubmit: one workspace, one project, the default pod reused", async () => {
    // First visit: create the workspace, then reload mid-checklist.
    load();
    await waitForCurrent("workspace");
    fillWorkspace("Acme");
    submit("workspace");
    await waitForCurrent("project");

    // Reload: the checklist resumes at the project step; no workspace form.
    load();
    await waitForCurrent("project");
    expect(step("workspace").dataset.status).toBe("done");
    expect(step("workspace").querySelector("form")).toBeNull();
    expect(within(step("workspace")).getByText(/acme/i)).toBeInTheDocument();

    // Double submit of the project form, then reload and look again.
    fillProject("Demo");
    submit("project");
    submit("project");
    await waitFor(() => expect(step("pod").dataset.status).toBe("done"));
    const podId = state().pods[0]?.id;

    load();
    await waitFor(() => expect(step("pod").dataset.status).toBe("done"));
    expect(step("project").querySelector("form")).toBeNull();
    expect(state().workspaces).toHaveLength(1);
    expect(state().projects.get("acme")).toHaveLength(1);
    expect(state().pods).toHaveLength(1);
    expect(state().pods[0]?.id).toBe(podId);
    expect(state().creates).toEqual({ workspace: 1, project: 1, pod: 1 });
  });

  it("a resubmit after a lost answer reuses what the first submit created", async () => {
    load();
    await waitForCurrent("workspace");
    state().dropNextWorkspaceAnswer = true;
    fillWorkspace("Acme");
    submit("workspace");
    // The create landed even though its answer was lost; the checklist
    // finds the workspace on its re-read instead of asking again.
    await waitForCurrent("project");

    state().dropNextProjectAnswer = true;
    fillProject("Demo");
    submit("project");
    await waitFor(() => expect(step("pod").dataset.status).toBe("done"));
    expect(state().creates).toEqual({ workspace: 1, project: 1, pod: 1 });
  });

  it("reuses a workspace and project that already exist without creating anything", async () => {
    const fake = state();
    fake.workspaces.push({
      id: uuid(),
      name: "Existing",
      slug: "existing",
      logo_url: null,
      total_members: 3,
      role: 20,
    });
    fake.projects.set("existing", []);
    load();
    await waitForCurrent("project");
    expect(within(step("workspace")).getByText(/existing/i)).toBeInTheDocument();
    expect(fake.creates.workspace).toBe(0);
  });

  it("waits for the default pod instead of creating one, and picks it up on recheck", async () => {
    state().delayDefaultPod = true;
    load();
    await waitForCurrent("workspace");
    fillWorkspace("Acme");
    submit("workspace");
    await waitForCurrent("project");
    fillProject("Demo");
    submit("project");
    await waitForCurrent("pod");
    expect(within(step("pod")).getByText(/has not appeared yet/i)).toBeInTheDocument();

    const fake = state();
    const created = fake.projects.get("acme")?.[0];
    if (created === undefined) throw new Error("project missing");
    addDefaultPod(fake, created);
    fireEvent.click(within(step("pod")).getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(step("pod").dataset.status).toBe("done"));
    expect(fake.pods).toHaveLength(1);
  });

  it("shows the taken message when the workspace address belongs to someone else", async () => {
    const fake = state();
    // Another account's workspace: the slug is taken but not listed for us.
    const { checkInstanceWorkspaceSlug } = await import("@open-dash/api-client");
    vi.mocked(checkInstanceWorkspaceSlug).mockResolvedValueOnce({ status: false });
    load();
    await waitForCurrent("workspace");
    fillWorkspace("Acme");
    submit("workspace");
    await waitFor(() => expect(within(step("workspace")).getByText(/address is taken/i)).toBeInTheDocument());
    expect(fake.creates.workspace).toBe(0);
    expect(step("workspace").dataset.status).toBe("current");
  });
});

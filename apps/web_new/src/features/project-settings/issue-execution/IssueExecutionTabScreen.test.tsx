// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Issue Execution tab (parity/specs/project-settings-general.md §PSET-009):
// the read view and its skeleton, the admin save with budget validation,
// the inert policy while automated runs are off, the no-cap memory, the
// cadence round-trip, the stage toggles and the inert non-admin form.
// Moved from the General tab, which keeps only identity and repository
// controls. The app client is a call-recording stub; auth and toasts are
// mocked so a case pins one outcome at a time.

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { TransportResponse } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { ROLE_ADMIN, ROLE_GUEST, ROLE_MEMBER } from "../../../core/session/permissions.js";

const harness = vi.hoisted(() => ({ role: 20 as number }));
const notify = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("@tanstack/react-router", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useNavigate: () => vi.fn(),
}));

vi.mock("../../../shared/shell/index.js", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  notifySuccess: notify.success,
  notifyError: notify.error,
  getToastManager: () => ({ add: () => undefined }),
}));

vi.mock("../components/ProjectSettingsLayout.js", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useProjectSettings: () => ({ role: harness.role }),
}));

import { generalKeys } from "../general/api/queries.js";
import { PROJECT_SAVED_MESSAGE, PROJECT_SAVED_TITLE } from "../general/api/mutations.js";
import { BUDGET_REQUIRED_MESSAGE } from "./rules.js";
import { ProjectSettingsIssueExecutionTab } from "./IssueExecutionTabScreen.js";

const UUID = "223e4567-e89b-12d3-a456-426614174001";
const PROJECT_PATH = `/api/workspaces/acme/projects/${UUID}/`;

function jsonResponse(url: string, status: number, body: unknown): TransportResponse {
  return { status, url, headers: { get: () => null }, text: async () => JSON.stringify(body) } as TransportResponse;
}

function projectRow(overrides: Record<string, unknown> = {}) {
  return {
    id: UUID,
    created_at: "2026-01-02T03:04:05Z",
    updated_at: "2026-02-03T04:05:06Z",
    created_by: null,
    updated_by: null,
    deleted_at: null,
    workspace: "123e4567-e89b-12d3-a456-426614174000",
    name: "Website relaunch",
    description: "Public site work",
    description_text: null,
    description_html: null,
    network: 2,
    identifier: "WEB",
    default_assignee: null,
    project_lead: null,
    emoji: null,
    icon_prop: null,
    module_view: true,
    cycle_view: false,
    issue_views_view: true,
    page_view: false,
    intake_view: true,
    inbox_view: false,
    is_time_tracking_enabled: false,
    is_issue_type_enabled: false,
    is_default: false,
    guest_view_all_features: false,
    members_can_edit_states: false,
    cover_image: null,
    cover_image_asset: null,
    cover_image_url: null,
    estimate: null,
    archive_in: 0,
    close_in: 0,
    logo_props: { in_use: "emoji", emoji: { value: "🌱" } },
    default_state: null,
    archived_at: null,
    timezone: "Europe/Lisbon",
    external_source: null,
    external_id: null,
    repo_url: "",
    base_branch: "develop",
    is_favorite: false,
    sort_order: null,
    member_role: null,
    anchor: null,
    members: [],
    next_work_item_sequence: 1,
    agent_executor_options: [
      { kind: "local_runner", available: true, reason_code: "" },
      { kind: "cloud_agent", available: true, reason_code: "" },
      { kind: "managed_runner", available: false, reason_code: "not_configured" },
    ],
    default_agent_executor: "local_runner",
    agent_ticking_enabled: true,
    agent_default_max_ticks: 7,
    agent_default_interval_seconds: 21_600,
    agent_review_default_interval_seconds: 21_600,
    agent_test_default_interval_seconds: 21_600,
    ...overrides,
  };
}

interface Call {
  method: string;
  url: string;
  body: unknown;
}

interface StubOptions {
  row?: () => Record<string, unknown>;
  hangDetail?: boolean;
  patchRows?: Array<Record<string, unknown>>;
}

function stubApi(options: StubOptions = {}) {
  const calls: Call[] = [];
  const patchRows = [...(options.patchRows ?? [])];
  let currentRow = options.row?.() ?? projectRow();
  createAppClient("https://api.test", (async (url: string, init: { method?: string; body?: string }) => {
    const method = init.method ?? "GET";
    const body: unknown = init.body === undefined ? undefined : JSON.parse(init.body);
    calls.push({ method, url, body });
    if (url.endsWith("/auth/get-csrf-token/")) return jsonResponse(url, 200, { csrf_token: "csrf" });
    if (url === `https://api.test${PROJECT_PATH}` && method === "GET") {
      if (options.hangDetail === true) return new Promise<never>(() => undefined);
      return jsonResponse(url, 200, currentRow);
    }
    if (url === `https://api.test${PROJECT_PATH}` && method === "PATCH") {
      currentRow =
        patchRows.shift() ??
        projectRow({
          ...(body as Record<string, unknown>),
          description_text: null,
          description_html: null,
          updated_at: "2026-02-04T00:00:00Z",
        });
      return jsonResponse(url, 200, currentRow);
    }
    throw new Error(`unexpected fetch ${method} ${url}`);
  }) as never);
  return { calls };
}

function renderTab(queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })): QueryClient {
  render(
    <QueryClientProvider client={queryClient}>
      <ProjectSettingsIssueExecutionTab workspaceSlug="acme" projectId={UUID} />
    </QueryClientProvider>
  );
  return queryClient;
}

async function renderLoaded(options: StubOptions = {}): Promise<{ calls: Call[]; queryClient: QueryClient }> {
  const { calls } = stubApi(options);
  const queryClient = renderTab();
  await waitFor(() => expect(screen.getByTestId("project-settings-issue-execution")).toBeInTheDocument());
  return { calls, queryClient };
}

function patchCalls(calls: Call[]): Call[] {
  return calls.filter((call) => call.method === "PATCH" && call.url === `https://api.test${PROJECT_PATH}`);
}

function save(): void {
  fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
}

function patchBodyAt(calls: Call[], index = 0): Record<string, unknown> {
  return (patchCalls(calls)[index]?.body ?? {}) as Record<string, unknown>;
}

afterEach(() => {
  cleanup();
  resetAppClient();
  harness.role = ROLE_ADMIN;
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe("PSET-009 read view", () => {
  it("draws a shaped skeleton until the row arrives", async () => {
    stubApi({ hangDetail: true });
    renderTab();
    expect(screen.getByTestId("project-settings-issue-execution-skeleton")).toBeInTheDocument();
    expect(screen.queryByTestId("project-settings-issue-execution")).not.toBeInTheDocument();
  });

  it("renders the moved execution policy", async () => {
    await renderLoaded();
    expect(screen.getByTestId("general-execution-target-note")).toHaveTextContent("runs on runners");
    expect(screen.getByRole("spinbutton", { name: "Run budget per work item" })).toHaveValue(7);
    expect(screen.getByTestId("general-cadence")).toHaveTextContent("6 hours");
  });

  it("marks the custom cadence when the stored rhythm is out of band", async () => {
    await renderLoaded({ row: () => projectRow({ agent_default_interval_seconds: 5_400 }) });
    expect(screen.getByTestId("general-cadence")).toHaveTextContent("Custom");
  });
});

describe("PSET-009 execution policy", () => {
  it("offers no executor choice and never writes one", async () => {
    const { calls } = await renderLoaded();
    expect(screen.queryByTestId("general-executor-trigger")).not.toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "Cloud agent" })).not.toBeInTheDocument();
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect("default_agent_executor" in patchBodyAt(calls)).toBe(false);
  });

  it("saves and confirms", async () => {
    const { calls, queryClient } = await renderLoaded();
    fireEvent.change(screen.getByRole("spinbutton", { name: "Run budget per work item" }), {
      target: { value: "9" },
    });
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls)).toMatchObject({ agent_ticking_enabled: true, agent_default_max_ticks: 9 });
    expect(notify.success).toHaveBeenCalledWith(PROJECT_SAVED_TITLE, PROJECT_SAVED_MESSAGE);
    expect(notify.error).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(queryClient.getQueryData(generalKeys.detail("acme", UUID))).toMatchObject({
        agent_default_max_ticks: 9,
      })
    );
  });

  it("never changes General fields on a save", async () => {
    const { calls } = await renderLoaded();
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    const body = patchBodyAt(calls);
    for (const field of ["name", "identifier", "description", "network", "timezone", "logo_props"]) {
      expect(field in body).toBe(false);
    }
  });

  it("leaves the policy visible but inert while automated runs are off", async () => {
    await renderLoaded();
    fireEvent.click(screen.getByTestId("general-ticking"));
    expect(screen.getByTestId("general-ticking")).toHaveAttribute("aria-checked", "false");
    const budget = screen.getByRole("spinbutton", { name: "Run budget per work item" });
    expect(budget).toBeDisabled();
    expect(screen.getByTestId("general-cadence-trigger")).toBeDisabled();
    expect(screen.getByTestId("general-nocap")).toBeDisabled();
    expect(budget).toHaveValue(7);
  });

  it("refuses a cleared budget while ticking, with a field error", async () => {
    const { calls } = await renderLoaded();
    fireEvent.change(screen.getByRole("spinbutton", { name: "Run budget per work item" }), { target: { value: "" } });
    save();
    expect(await screen.findByText(BUDGET_REQUIRED_MESSAGE)).toBeInTheDocument();
    expect(patchCalls(calls)).toHaveLength(0);
  });

  it("remembers the capped value across a no-cap tick", async () => {
    const budget = () => screen.getByRole("spinbutton", { name: "Run budget per work item" }) as HTMLInputElement;
    const { calls } = await renderLoaded();
    fireEvent.change(budget(), { target: { value: "12" } });
    fireEvent.click(screen.getByTestId("general-nocap"));
    expect(budget()).toHaveValue(null);
    fireEvent.click(screen.getByTestId("general-nocap"));
    expect(budget()).toHaveValue(12);
    fireEvent.change(budget(), { target: { value: "3" } });
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls).agent_default_max_ticks).toBe(3);
  });

  it("writes the no-cap sentinel", async () => {
    const { calls } = await renderLoaded();
    fireEvent.click(screen.getByTestId("general-nocap"));
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls).agent_default_max_ticks).toBe(-1);
  });

  it("keeps the typed budget across a no-cap save so unticking restores it", async () => {
    const budget = () => screen.getByRole("spinbutton", { name: "Run budget per work item" }) as HTMLInputElement;
    const { calls } = await renderLoaded();
    fireEvent.change(budget(), { target: { value: "7" } });
    fireEvent.click(screen.getByTestId("general-nocap"));
    expect(budget()).toHaveValue(null);
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls).agent_default_max_ticks).toBe(-1);
    await waitFor(() => expect(screen.getByTestId("general-nocap")).toBeChecked());
    fireEvent.click(screen.getByTestId("general-nocap"));
    expect(budget()).toHaveValue(7);
  });

  it("writes a picked cadence to every stage", async () => {
    const user = userEvent.setup();
    const { calls } = await renderLoaded();
    await user.click(screen.getByTestId("general-cadence-trigger"));
    await user.click(screen.getByRole("option", { name: "6 hours" }));
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls)).toMatchObject({
      agent_default_interval_seconds: 21_600,
      agent_review_default_interval_seconds: 21_600,
      agent_test_default_interval_seconds: 21_600,
    });
  });

  it("leaves per-stage rhythms alone on an unrelated save", async () => {
    const { calls } = await renderLoaded();
    fireEvent.click(screen.getByTestId("general-ticking"));
    save();
    await waitFor(() => expect(patchCalls(calls)).toHaveLength(1));
    expect(patchBodyAt(calls)["agent_default_interval_seconds"]).toBeUndefined();
    expect(patchBodyAt(calls)["agent_review_default_interval_seconds"]).toBeUndefined();
    expect(patchBodyAt(calls)["agent_test_default_interval_seconds"]).toBeUndefined();
  });

  it("dims and disables every control for a non-admin, with no save", async () => {
    harness.role = ROLE_GUEST;
    await renderLoaded();
    expect(screen.getByTestId("project-settings-issue-execution").className).toMatch(/opacity-60/);
    expect(screen.getByRole("spinbutton", { name: "Run budget per work item" })).toBeDisabled();
    expect(screen.getByTestId("general-ticking")).toHaveAttribute("aria-disabled", "true");
    expect(screen.queryByRole("button", { name: "Save changes" })).not.toBeInTheDocument();
  });

  it.each([ROLE_MEMBER, ROLE_GUEST])("leaves role %i read-only", async (role) => {
    harness.role = role;
    await renderLoaded();
    expect(screen.getByRole("spinbutton", { name: "Run budget per work item" })).toBeDisabled();
  });
});

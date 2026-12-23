// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// One cycle row: the name links the detail address, then the ring,
// the lifecycle marker, the date span, and the extras for the row's
// state; the eye opens the quick look.

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { fireEvent, render, screen } from "@testing-library/react";
import type { CycleRow as CycleRowData } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { UNKNOWN_CYCLE_MEMBER, type CycleMemberEntry } from "../lib/cycleMembers.js";
import { CYCLES_CYCLE_ID, CYCLES_PROJECT_ID, makeCycleRow } from "../testing.js";
import { CycleRow, type CycleRowProps } from "./CycleRow.js";

const CREATOR_ID = "123e4567-e89b-12d3-a456-426614174010";
const ASSIGNEE_ID = "123e4567-e89b-12d3-a456-426614174011";

function directory(): Map<string, CycleMemberEntry> {
  return new Map([
    [CREATOR_ID, { displayName: "Ada Lovelace", avatarUrl: "https://cdn.test/ada.png" }],
    [ASSIGNEE_ID, { displayName: "Grace Hopper", avatarUrl: null }],
  ]);
}

async function renderRow(
  props: Partial<CycleRowProps> & { cycle: CycleRowData; onPeek?: (cycleId: string) => void }
): Promise<ReturnType<typeof render>> {
  const onPeek = props.onPeek ?? (() => undefined);
  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const wsRoute = createRoute({ getParentRoute: () => rootRoute, path: "/$ws", component: () => <Outlet /> });
  const listRoute = createRoute({
    getParentRoute: () => wsRoute,
    path: "projects/$projectId/cycles",
    component: () => (
      <CycleRow
        workspaceSlug="acme"
        projectId={CYCLES_PROJECT_ID}
        projectTimeZone="UTC"
        directory={directory()}
        showFavoriteMarker
        onPeek={onPeek}
        canMutate
        currentProject={{ id: CYCLES_PROJECT_ID, name: "Website relaunch", identifier: "WEB" }}
        {...props}
        cycle={props.cycle}
      />
    ),
  });
  const detailRoute = createRoute({
    getParentRoute: () => wsRoute,
    path: "projects/$projectId/cycles/$cycleId",
    component: () => <p>detail</p>,
  });
  const router = createRouter({
    routeTree: rootRoute.addChildren([wsRoute.addChildren([listRoute, detailRoute])]),
    history: createMemoryHistory({ initialEntries: [`/acme/projects/${CYCLES_PROJECT_ID}/cycles`] }),
    defaultPreload: false,
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const result = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
  await screen.findByTestId("cycle-row");
  return result;
}

beforeEach(() => {
  // The row's transfer dialog reads the picker client at render; the
  // dialog stays closed so no request fires.
  createAppClient("https://api.test", (() =>
    Promise.resolve({
      status: 200,
      url: "https://api.test/",
      headers: { get: () => null },
      text: async () => "[]",
    })) as never);
});

afterEach(() => {
  resetAppClient();
});

function upcomingRow(overrides: Partial<CycleRowData> = {}): CycleRowData {
  return makeCycleRow({
    status: "upcoming",
    total_issues: 2,
    completed_issues: 0,
    cancelled_issues: 0,
    assignee_ids: [ASSIGNEE_ID],
    created_by: CREATOR_ID,
    ...overrides,
  });
}

describe("CycleRow", async () => {
  it("links the name to the canonical detail address", async () => {
    await renderRow({ cycle: upcomingRow({ name: "Cycle 7" }) });
    const link = screen.getByRole("link");
    expect(link).toHaveAttribute("href", `/acme/projects/${CYCLES_PROJECT_ID}/cycles/${CYCLES_CYCLE_ID}`);
    expect(link).toHaveTextContent("Cycle 7");
  });

  it("opens the peek from the row body when the cycle is archived instead of linking", async () => {
    const onPeek = vi.fn();
    await renderRow({ cycle: upcomingRow({ name: "Archived alpha", archived_at: "2026-03-01T00:00:00Z" }), onPeek });
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
    const bodyButton = screen.getByText("Archived alpha").closest("button");
    expect(bodyButton).not.toBeNull();
    fireEvent.click(bodyButton as HTMLElement);
    expect(onPeek).toHaveBeenCalledWith(CYCLES_CYCLE_ID);
  });

  it("keeps the live row a link that does not call onPeek", async () => {
    const onPeek = vi.fn();
    await renderRow({ cycle: upcomingRow({ name: "Live alpha", archived_at: null }), onPeek });
    const link = screen.getByRole("link");
    expect(link).toHaveTextContent("Live alpha");
    expect(link).toHaveAttribute("href", `/acme/projects/${CYCLES_PROJECT_ID}/cycles/${CYCLES_CYCLE_ID}`);
    expect(onPeek).not.toHaveBeenCalled();
  });

  it("shows the ring, marker, dates, count, and creator plus assignees on upcoming rows", async () => {
    await renderRow({ cycle: upcomingRow() });
    expect(screen.getByRole("img", { name: "0% complete" })).toBeInTheDocument();
    expect(screen.getByText("Yet to start")).toBeInTheDocument();
    expect(screen.getByTestId("cycle-date-span")).toHaveTextContent("Sep 01 - Dec 31, 2026");
    expect(screen.getByText("2")).toBeInTheDocument();
    expect(screen.getByText("work items")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Ada Lovelace" })).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Grace Hopper" })).toBeInTheDocument();
    expect(screen.queryByLabelText("No assignees")).not.toBeInTheDocument();
  });

  it("shows the count on drafts with the members icon when nobody is assigned", async () => {
    await renderRow({
      cycle: upcomingRow({ status: "draft", total_issues: 0, assignee_ids: [], created_by: CREATOR_ID }),
    });
    expect(screen.getByText("Draft")).toBeInTheDocument();
    expect(screen.getByText("0")).toBeInTheDocument();
    expect(screen.getByLabelText("No assignees")).toBeInTheDocument();
  });

  it("shows the creator alone on the active row with no count", async () => {
    await renderRow({ cycle: upcomingRow({ status: "current" }) });
    expect(screen.getByText("In progress")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Ada Lovelace" })).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: "Grace Hopper" })).not.toBeInTheDocument();
    expect(screen.queryByText("work items")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("No assignees")).not.toBeInTheDocument();
  });

  it("renders no creator avatar when the row carries none", async () => {
    await renderRow({ cycle: upcomingRow({ status: "current", created_by: null }) });
    expect(screen.queryByRole("img", { name: "Ada Lovelace" })).not.toBeInTheDocument();
    expect(screen.queryByRole("img", { name: UNKNOWN_CYCLE_MEMBER.displayName })).not.toBeInTheDocument();
  });

  it("renders assignees without a creator on upcoming rows", async () => {
    await renderRow({ cycle: upcomingRow({ created_by: undefined }) });
    expect(screen.queryByRole("img", { name: "Ada Lovelace" })).not.toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Grace Hopper" })).toBeInTheDocument();
  });

  it("falls back to the unknown member for ids missing from the directory", async () => {
    await renderRow({
      cycle: upcomingRow({
        created_by: "123e4567-e89b-12d3-a456-426614174099",
        assignee_ids: ["123e4567-e89b-12d3-a456-426614174098"],
      }),
    });
    expect(screen.getAllByRole("img", { name: "Unknown member" })).toHaveLength(2);
  });

  it("reads the frozen snapshot on completed rows with no count", async () => {
    await renderRow({
      cycle: upcomingRow({
        status: "completed",
        total_issues: 9,
        completed_issues: 8,
        cancelled_issues: 0,
        assignee_ids: [],
        progress_snapshot: { total_issues: 4, completed_issues: 4, cancelled_issues: 0 },
      }),
    });
    expect(screen.getByText("Completed")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "100% complete" })).toBeInTheDocument();
    expect(screen.queryByText("work items")).not.toBeInTheDocument();
  });

  it("marks favorites selected and plain rows unselected", async () => {
    const { unmount } = await renderRow({ cycle: upcomingRow({ is_favorite: true }) });
    expect(screen.getByTestId("cycle-favorite-marker")).toHaveAttribute("data-favorite", "true");
    expect(screen.getByRole("button", { name: "Remove Cycle 7 from favorites" })).toBeInTheDocument();
    unmount();
    await renderRow({ cycle: upcomingRow({ is_favorite: false }) });
    expect(screen.getByTestId("cycle-favorite-marker")).toHaveAttribute("data-favorite", "false");
    expect(screen.getByRole("button", { name: "Add Cycle 7 to favorites" })).toBeInTheDocument();
  });

  it("hides the star when the marker is not offered", async () => {
    await renderRow({ cycle: upcomingRow(), showFavoriteMarker: false });
    expect(screen.queryByTestId("cycle-favorite-marker")).not.toBeInTheDocument();
  });

  it("offers the counted transfer action on finished rows holding work", async () => {
    const { unmount } = await renderRow({
      cycle: upcomingRow({ status: "completed", total_issues: 3, completed_issues: 1, cancelled_issues: 0 }),
    });
    expect(screen.getByRole("button", { name: "Transfer 2 work items" })).toBeInTheDocument();
    unmount();
    await renderRow({ cycle: upcomingRow({ status: "upcoming" }) });
    expect(screen.queryByRole("button", { name: /Transfer \d+ work items/ })).not.toBeInTheDocument();
  });

  it("hides the transfer action from guests and drained rows", async () => {
    const drained = upcomingRow({ status: "completed", total_issues: 1, completed_issues: 1, cancelled_issues: 0 });
    const { unmount } = await renderRow({ cycle: drained });
    expect(screen.queryByRole("button", { name: /Transfer \d+ work items/ })).not.toBeInTheDocument();
    unmount();
    const holding = upcomingRow({ status: "completed", total_issues: 3, completed_issues: 1, cancelled_issues: 0 });
    await renderRow({ cycle: holding, canMutate: false });
    expect(screen.queryByRole("button", { name: /Transfer \d+ work items/ })).not.toBeInTheDocument();
  });

  it("renders no date element for undated rows and the single date for one-sided ranges", async () => {
    const { unmount } = await renderRow({ cycle: upcomingRow({ start_date: null, end_date: null }) });
    expect(screen.queryByTestId("cycle-date-span")).not.toBeInTheDocument();
    unmount();
    await renderRow({ cycle: upcomingRow({ start_date: "2026-09-01T12:00:00Z", end_date: null }) });
    expect(screen.getByTestId("cycle-date-span")).toHaveTextContent("Sep 01, 2026");
  });

  it("opens the quick look from the eye", async () => {
    const onPeek = vi.fn();
    await renderRow({ cycle: upcomingRow({ name: "Cycle 7" }), onPeek });
    fireEvent.click(screen.getByRole("button", { name: "Quick look at Cycle 7" }));
    expect(onPeek).toHaveBeenCalledWith(CYCLES_CYCLE_ID);
  });

  it("defaults the count to zero when the row omits counters", async () => {
    const row = upcomingRow({ total_issues: undefined, completed_issues: undefined, cancelled_issues: undefined });
    await renderRow({ cycle: row });
    expect(screen.getByText("0")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "0% complete" })).toBeInTheDocument();
  });

  it("mounts the row menu trigger beside the quick look", async () => {
    await renderRow({ cycle: upcomingRow({ name: "Cycle 7" }) });
    expect(screen.getByRole("button", { name: "Cycle actions for Cycle 7" })).toBeInTheDocument();
  });

  it("frames the row as a divider-separated row by default", async () => {
    await renderRow({ cycle: upcomingRow({ name: "Cycle 7" }) });
    const row = screen.getByTestId("cycle-row");
    expect(row.className).toContain("border-b");
    expect(row.className).not.toContain("rounded-");
  });

  it("frames the row as a card for the narrow-screen gallery", async () => {
    await renderRow({ cycle: upcomingRow({ name: "Cycle 7" }), presentation: "card" });
    const row = screen.getByTestId("cycle-row");
    expect(row.className).toContain("rounded-");
    expect(row.className).not.toContain("border-b");
    expect(screen.getByRole("link")).toHaveTextContent("Cycle 7");
  });

  it("keeps the eye and the transfer action visible on narrow screens", async () => {
    await renderRow({
      cycle: upcomingRow({ name: "Cycle 7", status: "completed", total_issues: 3, completed_issues: 1 }),
    });
    expect(screen.getByRole("button", { name: "Quick look at Cycle 7" }).className).toContain("max-md:opacity-100");
    expect(screen.getByRole("button", { name: "Transfer 2 work items" }).className).toContain("max-md:opacity-100");
  });
});

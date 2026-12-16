// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// States leaf (PSET-001/PSET-004): the route mounts the settings shell
// around the tab body, gates it for the role and keeps its own address.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const harness = vi.hoisted(() => ({
  params: { ws: "acme", projectId: "223e4567-e89b-12d3-a456-426614174001" },
  role: 20,
  workspaceRole: 20,
}));

vi.mock("../../../../../../shared/shell/index.js", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useNarrowViewport: () => false,
}));

vi.mock("../../../../../../features/auth/queries.js", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useProjectRow: () => ({
    status: "success",
    data: { id: harness.params.projectId, name: "Website relaunch", identifier: "WEB", logo_props: {} },
    isPending: false,
    isSuccess: true,
  }),
  useProjectRoles: () => ({
    status: "success",
    data: { [harness.params.projectId]: harness.role },
    isPending: false,
    isSuccess: true,
  }),
  useWorkspaceMembership: () => ({ status: "success", data: { role: harness.workspaceRole }, isPending: false }),
  useJoinProject: () => ({ isPending: false, mutate: vi.fn() }),
}));

import { renderInRouter } from "../../../../../../features/project-settings/testing.js";

vi.mock("../../../../../../features/project-states/components/StatesTab.js", () => ({
  StatesTab: () => <div data-testid="states-tab-stub" />,
}));
import { Route } from "./states.js";

function renderRoute(): void {
  vi.spyOn(Route, "useParams").mockReturnValue(harness.params);
  const Component = Route.options.component;
  if (!Component) throw new Error("states route has no component");
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      {renderInRouter(`/acme/settings/projects/${harness.params.projectId}/states/`, <Component />)}
    </QueryClientProvider>
  );
}

afterEach(() => {
  harness.role = 20;
  harness.workspaceRole = 20;
  vi.restoreAllMocks();
});

describe("states settings route", () => {
  it("primes the shell and tab chunks without a data read", async () => {
    const beforeLoad = Route.options.beforeLoad;
    if (!beforeLoad) throw new Error("settings route has no chunk prefetch");
    const fetch = vi.spyOn(globalThis, "fetch");
    await beforeLoad({} as never);
    expect(fetch).not.toHaveBeenCalled();
  });

  it("mounts the tab inside the shell for an admin", async () => {
    renderRoute();
    await waitFor(() => expect(screen.getByTestId("project-settings-shell")).toBeInTheDocument());
    expect(screen.getByRole("heading", { level: 1, name: "States" })).toBeInTheDocument();
    expect(screen.getByTestId("states-tab-stub")).toBeInTheDocument();
    expect(screen.getByTestId("project-settings-tab-states")).toHaveAttribute("data-active", "true");
  });

  it("refuses a role the page does not admit, keeping the rail", async () => {
    harness.role = 5;
    harness.workspaceRole = 5;
    renderRoute();
    await waitFor(() => expect(screen.getByTestId("project-settings-denied")).toBeInTheDocument());
    expect(screen.getByTestId("project-settings-sidebar")).toBeInTheDocument();
  });
});

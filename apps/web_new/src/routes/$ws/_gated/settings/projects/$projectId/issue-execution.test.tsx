// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Issue Execution route composition: the route mounts the settings
// screen with its params around the execution policy form. No loader
// prefetch by design — the form loads client-side so the skeleton
// renders while pending.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import * as React from "react";
import { renderInRouter } from "../../../../../../features/project-settings/testing.js";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../../../../core/api/client.js";
import {
  membershipQueryOptions,
  projectQueryOptions,
  projectRolesQueryOptions,
} from "../../../../../../features/auth/index.js";
import { generalDetailQueryOptions } from "../../../../../../features/project-settings/general/api/queries.js";
import { Route } from "./issue-execution.js";

const PARAMS = { ws: "acme", projectId: "223e4567-e89b-12d3-a456-426614174001" };

afterEach(() => {
  resetAppClient();
  vi.restoreAllMocks();
});

describe("issue-execution route", () => {
  it("carries no loader prefetch", () => {
    expect(Route.options.beforeLoad).toBeUndefined();
  });

  it("mounts the settings screen with the route params", async () => {
    vi.spyOn(Route, "useParams").mockReturnValue(PARAMS);
    const apiClient = createAppClient("https://api.test", (() => {
      throw new Error("unexpected network fetch in a seeded render");
    }) as never);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(projectQueryOptions(apiClient, PARAMS.ws, PARAMS.projectId).queryKey, {
      id: PARAMS.projectId,
      name: "Website relaunch",
      identifier: "WEB",
      logo_props: {},
    } as never);
    queryClient.setQueryData(projectRolesQueryOptions(apiClient, PARAMS.ws).queryKey, {
      [PARAMS.projectId]: 20,
    });
    queryClient.setQueryData(membershipQueryOptions(apiClient, PARAMS.ws).queryKey, {
      role: 20,
    } as never);
    queryClient.setQueryData(generalDetailQueryOptions(apiClient, PARAMS.ws, PARAMS.projectId).queryKey, {
      id: PARAMS.projectId,
      name: "Website relaunch",
      identifier: "WEB",
      logo_props: {},
      agent_ticking_enabled: true,
      agent_default_max_ticks: 7,
      agent_default_interval_seconds: 21_600,
      agent_review_default_interval_seconds: 21_600,
      agent_test_default_interval_seconds: 21_600,
    } as never);
    const Component = Route.options.component;
    if (!Component) throw new Error("issue-execution route has no component");
    render(
      <QueryClientProvider client={queryClient}>
        {renderInRouter(`/acme/settings/projects/${PARAMS.projectId}/`, <Component />)}
      </QueryClientProvider>
    );
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Issue Execution" })).toBeInTheDocument());
    expect(screen.getByTestId("project-settings-page")).toBeInTheDocument();
    expect(screen.getByTestId("general-execution-target-note")).toHaveTextContent("runs on runners");
  });
});

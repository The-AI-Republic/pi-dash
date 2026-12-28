// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Merged Features tab body: every registry entry renders its own row
// with an independent switch, each row carries an anchor id, and a
// fragment in the address scrolls to its row on mount.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const harness = vi.hoisted(() => ({
  project: { issue_views_view: false, cycle_view: true, inbox_view: false, module_view: false, page_view: true } as
    | Record<string, boolean>
    | undefined,
  pending: false,
  mutate: vi.fn(),
}));

vi.mock("../../../features/project-settings/index.js", () => ({
  useProjectSettings: () => ({ workspaceSlug: "acme", projectId: "p1", role: 20, project: null }),
}));

vi.mock("../../../features/auth/index.js", () => ({
  useProjectRow: () => ({ data: harness.project, isPending: harness.pending }),
}));

const mocked = vi.hoisted(() => ({ settle: vi.fn(), notifyPending: vi.fn() }));

vi.mock("../../../shared/shell/index.js", () => ({
  notifyPending: mocked.notifyPending,
}));

vi.mock("../api/featureQueries.js", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useUpdateProjectFeature: () => ({ mutate: harness.mutate, isPending: harness.pending }),
}));

import { PROJECT_FEATURE_LIST, projectFeatureAnchor } from "../lib/registry.js";
import { ProjectFeaturesSettingsList } from "./ProjectFeaturesSettingsList.js";

function renderList(): void {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ProjectFeaturesSettingsList />
    </QueryClientProvider>
  );
}

beforeEach(() => {
  harness.project = {
    issue_views_view: false,
    cycle_view: true,
    inbox_view: false,
    module_view: false,
    page_view: true,
  };
  harness.pending = false;
  harness.mutate.mockReset();
  mocked.settle.mockReset();
  mocked.notifyPending.mockReset();
  mocked.notifyPending.mockImplementation(() => ({ id: "t1", settle: mocked.settle }));
  window.location.hash = "";
});

afterEach(() => {
  window.location.hash = "";
  vi.clearAllMocks();
});

describe("ProjectFeaturesSettingsList", () => {
  it("renders one row per registry entry with its switch and explainer", () => {
    renderList();
    const list = screen.getByTestId("project-features-settings-list");
    expect(within(list).getAllByTestId("project-feature-settings")).toHaveLength(PROJECT_FEATURE_LIST.length);
    for (const feature of PROJECT_FEATURE_LIST) {
      expect(screen.getByRole("switch", { name: feature.switchLabel })).toBeInTheDocument();
      expect(screen.getByText(feature.explainer)).toBeInTheDocument();
      const row = document.getElementById(projectFeatureAnchor(feature.key));
      if (row === null) throw new Error(`missing anchor row for ${feature.key}`);
      expect(within(row).getByTestId("project-feature-settings")).toHaveAttribute("data-feature", feature.key);
    }
  });

  it("mirrors the loaded project row on every switch", () => {
    renderList();
    expect(screen.getByRole("switch", { name: "Enable views" })).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("switch", { name: "Enable cycles" })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("switch", { name: "Enable intake" })).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("switch", { name: "Enable modules" })).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("switch", { name: "Enable pages" })).toHaveAttribute("aria-checked", "true");
  });

  it("writes each flag independently without touching the others", async () => {
    const user = userEvent.setup();
    renderList();
    await user.click(screen.getByRole("switch", { name: "Enable views" }));
    await user.click(screen.getByRole("switch", { name: "Enable cycles" }));
    expect(harness.mutate).toHaveBeenCalledTimes(2);
    expect(harness.mutate).toHaveBeenNthCalledWith(
      1,
      { projectId: "p1", patch: { issue_views_view: true } },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) })
    );
    expect(harness.mutate).toHaveBeenNthCalledWith(
      2,
      { projectId: "p1", patch: { cycle_view: false } },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) })
    );
  });

  it("scrolls to the row the address fragment names", () => {
    const scrollIntoView = vi.fn();
    window.HTMLElement.prototype.scrollIntoView = scrollIntoView;
    try {
      window.location.hash = `#${projectFeatureAnchor("modules")}`;
      renderList();
      expect(scrollIntoView).toHaveBeenCalledTimes(1);
    } finally {
      // @ts-expect-error jsdom has no scrollIntoView to restore
      delete window.HTMLElement.prototype.scrollIntoView;
    }
  });

  it("scrolls nowhere without a fragment", () => {
    const scrollIntoView = vi.fn();
    window.HTMLElement.prototype.scrollIntoView = scrollIntoView;
    try {
      renderList();
      expect(scrollIntoView).not.toHaveBeenCalled();
    } finally {
      // @ts-expect-error jsdom has no scrollIntoView to restore
      delete window.HTMLElement.prototype.scrollIntoView;
    }
  });
});

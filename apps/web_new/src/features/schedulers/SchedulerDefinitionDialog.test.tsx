// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError, type Scheduler } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../core/api/client.js";

const { contracts } = vi.hoisted(() => ({
  contracts: { createScheduler: vi.fn(), updateScheduler: vi.fn() },
}));

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@open-dash/api-client")>();
  return { ...original, ...contracts };
});
vi.mock("../../shared/shell/index.js", () => ({ notifyError: vi.fn(), notifySuccess: vi.fn() }));

import { SchedulerDefinitionDialog } from "./SchedulerDefinitionDialog.js";
import { NAME_NEEDS_ALNUM_MESSAGE } from "./definition.js";

const SLUG = "acme";

const DUPLICATE_NAME_MESSAGE = "A scheduler with the same name already exists in this workspace.";

function row(overrides: Partial<Scheduler> = {}): Scheduler {
  return {
    id: "123e4567-e89b-12d3-a456-426614174000",
    workspace: "223e4567-e89b-12d3-a456-426614174000",
    slug: "weekly-report",
    name: "Weekly report",
    description: "Summary",
    prompt: "Review the week",
    color: "#5e6ad2",
    source: "builtin",
    is_builtin: false,
    is_enabled: true,
    active_binding_count: 2,
    created_at: "2026-10-01T00:00:00Z",
    updated_at: "2026-10-02T00:00:00Z",
    ...overrides,
  };
}

function setup(scheduler: Scheduler | null = null, open = true) {
  const onClose = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <SchedulerDefinitionDialog workspaceSlug={SLUG} open={open} scheduler={scheduler} onClose={onClose} />
    </QueryClientProvider>
  );
  return { onClose };
}

function handlePreview(): string {
  const preview = screen.getByTestId("scheduler-handle-preview");
  return preview.textContent ?? "";
}

beforeEach(() => {
  vi.clearAllMocks();
  createAppClient("https://api.test", () => new Promise<never>(() => {}));
});
afterEach(() => resetAppClient());

describe("SchedulerDefinitionDialog", () => {
  it("renders no form while closed", () => {
    setup(null, false);
    expect(screen.queryByRole("form")).not.toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("shows no handle input and previews the derived handle", async () => {
    const user = userEvent.setup();
    setup();
    expect(screen.queryByLabelText("Handle")).not.toBeInTheDocument();
    expect(handlePreview()).toContain("—");
    await user.type(screen.getByLabelText("Name"), "Weekly Report!");
    expect(handlePreview()).toContain("weekly-report");
    await user.clear(screen.getByLabelText("Name"));
    await user.type(screen.getByLabelText("Name"), "Changed Name");
    expect(handlePreview()).toContain("changed-name");
  });

  it("validates blank and letter-less create values inline", async () => {
    const user = userEvent.setup();
    setup();
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    expect(await screen.findByText("Enter a scheduler name.")).toBeInTheDocument();
    expect(screen.getByText("Enter the base prompt.")).toBeInTheDocument();
    expect(contracts.createScheduler).not.toHaveBeenCalled();
    await user.type(screen.getByLabelText("Name"), "!!!");
    await user.type(screen.getByLabelText("Base prompt"), "Prompt");
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    expect(await screen.findByText(NAME_NEEDS_ALNUM_MESSAGE)).toBeInTheDocument();
    expect(contracts.createScheduler).not.toHaveBeenCalled();
  });

  it("submits every create field without a slug and closes after success", async () => {
    const user = userEvent.setup();
    contracts.createScheduler.mockResolvedValue(row());
    const { onClose } = setup();
    await user.type(screen.getByLabelText("Name"), "Weekly report");
    await user.type(screen.getByLabelText("Description"), "Summary");
    await user.type(screen.getByLabelText("Base prompt"), "Review the week");
    await user.click(screen.getByRole("switch", { name: "Scheduler enabled" }));
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    await waitFor(() => expect(contracts.createScheduler).toHaveBeenCalled());
    expect(contracts.createScheduler).toHaveBeenCalledWith(expect.anything(), SLUG, {
      name: "Weekly report",
      description: "Summary",
      prompt: "Review the week",
      color: "#3b82f6",
      is_enabled: false,
    });
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("maps a duplicate name inline under Name and stays open", async () => {
    const user = userEvent.setup();
    contracts.createScheduler.mockRejectedValue(
      new ApiError({
        status: 400,
        code: "invalid",
        message: "Rejected",
        fields: { name: [DUPLICATE_NAME_MESSAGE] },
      })
    );
    const { onClose } = setup();
    await user.type(screen.getByLabelText("Name"), "Weekly report");
    await user.type(screen.getByLabelText("Base prompt"), "Review");
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    expect(await screen.findByText(DUPLICATE_NAME_MESSAGE)).toBeInTheDocument();
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("prefills edit, previews the re-derived handle, and omits it from the patch", async () => {
    const user = userEvent.setup();
    contracts.updateScheduler.mockResolvedValue({ ...row(), name: "Renamed" });
    const { onClose } = setup(row());
    expect(screen.queryByLabelText("Handle")).not.toBeInTheDocument();
    expect(handlePreview()).toContain("weekly-report");
    expect(screen.getByLabelText("Description")).toHaveValue("Summary");
    await user.clear(screen.getByLabelText("Name"));
    await user.type(screen.getByLabelText("Name"), "Renamed");
    expect(handlePreview()).toContain("renamed");
    await user.click(screen.getByRole("button", { name: "Save scheduler" }));
    await waitFor(() => expect(contracts.updateScheduler).toHaveBeenCalled());
    expect(contracts.updateScheduler).toHaveBeenCalledWith(expect.anything(), SLUG, row().id, {
      name: "Renamed",
      description: "Summary",
      prompt: "Review the week",
      color: "#5e6ad2",
      is_enabled: true,
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("keeps the stored handle preview for a built-in scheduler", async () => {
    const user = userEvent.setup();
    contracts.updateScheduler.mockResolvedValue(row({ name: "My Audit" }));
    setup(row({ slug: "security-audit", name: "Security Audit", is_builtin: true }));
    expect(handlePreview()).toContain("security-audit");
    await user.clear(screen.getByLabelText("Name"));
    await user.type(screen.getByLabelText("Name"), "My Audit");
    // Built-in handles never change, so the preview holds the stored slug.
    expect(handlePreview()).toContain("security-audit");
    expect(handlePreview()).not.toContain("my-audit");
  });

  it("accepts a preset color in the create payload", async () => {
    const user = userEvent.setup();
    contracts.createScheduler.mockResolvedValue(row());
    setup();
    await user.type(screen.getByLabelText("Name"), "Weekly report");
    await user.type(screen.getByLabelText("Base prompt"), "Review the week");
    await user.click(screen.getByRole("button", { name: "Scheduler color #ef4444" }));
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    await waitFor(() => expect(contracts.createScheduler).toHaveBeenCalled());
    expect(contracts.createScheduler).toHaveBeenCalledWith(
      expect.anything(),
      SLUG,
      expect.objectContaining({ color: "#ef4444" })
    );
  });

  it("accepts a custom color through More in the create payload", async () => {
    const user = userEvent.setup();
    contracts.createScheduler.mockResolvedValue(row());
    setup();
    await user.type(screen.getByLabelText("Name"), "Weekly report");
    await user.type(screen.getByLabelText("Base prompt"), "Review the week");
    const custom = screen.getByLabelText("Custom color");
    fireEvent.change(custom, { target: { value: "#112233" } });
    expect(custom).toHaveValue("#112233");
    await user.click(screen.getByRole("button", { name: "Create scheduler" }));
    await waitFor(() => expect(contracts.createScheduler).toHaveBeenCalled());
    expect(contracts.createScheduler).toHaveBeenCalledWith(
      expect.anything(),
      SLUG,
      expect.objectContaining({ color: "#112233" })
    );
  });

  it("closes through cancel and the dialog close control", async () => {
    const user = userEvent.setup();
    const first = setup();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(first.onClose).toHaveBeenCalledTimes(1);
  });

  it("closes through the dialog close control", async () => {
    const user = userEvent.setup();
    const { onClose } = setup();
    await user.click(screen.getByRole("button", { name: "Close dialog" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

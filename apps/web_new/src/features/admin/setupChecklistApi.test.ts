// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Failure paths of the reuse-first writes: a failed create keeps its own
// error when the follow-up read also fails, and a create the server
// refuses because the slug was taken meanwhile reads as "taken".
import { ApiError, type ApiClient, type Workspace } from "@open-dash/api-client";
import { afterEach, describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  listWorkspaces: vi.fn(),
  checkInstanceWorkspaceSlug: vi.fn(),
  createInstanceWorkspace: vi.fn(),
  listProjects: vi.fn(),
  createProject: vi.fn(),
}));

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@open-dash/api-client")>();
  return { ...actual, ...api };
});

import { ensureSetupProject, ensureSetupWorkspace, resetSetupSingleFlight } from "./setupChecklistApi.js";
import { WorkspaceSlugTakenError } from "./workspaceCreate.js";

const client = {} as ApiClient;
const input = { name: "Acme", slug: "acme", organization_size: "Just myself" };

const workspace: Workspace = { id: "w1", name: "Acme", slug: "acme", logo_url: null, total_members: 1, role: 20 };

afterEach(() => {
  vi.resetAllMocks();
  resetSetupSingleFlight();
});

describe("ensureSetupWorkspace failures", () => {
  it("rethrows the create error when the follow-up read also fails", async () => {
    const createError = new ApiError({ code: "server", status: 500, message: "create failed" });
    api.listWorkspaces.mockResolvedValueOnce([]).mockRejectedValueOnce(new Error("re-read failed"));
    api.checkInstanceWorkspaceSlug.mockResolvedValue({ status: true });
    api.createInstanceWorkspace.mockRejectedValue(createError);
    await expect(ensureSetupWorkspace(client, input)).rejects.toBe(createError);
  });

  it("reports a create refused with 409 as the slug being taken", async () => {
    api.listWorkspaces.mockResolvedValue([]);
    api.checkInstanceWorkspaceSlug.mockResolvedValue({ status: true });
    api.createInstanceWorkspace.mockRejectedValue(
      new ApiError({ code: "conflict", status: 409, message: "taken", body: { slug: "exists" } })
    );
    await expect(ensureSetupWorkspace(client, input)).rejects.toBeInstanceOf(WorkspaceSlugTakenError);
  });

  it("still reuses a workspace that landed despite the 409", async () => {
    api.listWorkspaces.mockResolvedValueOnce([]).mockResolvedValue([workspace]);
    api.checkInstanceWorkspaceSlug.mockResolvedValue({ status: true });
    api.createInstanceWorkspace.mockRejectedValue(new ApiError({ code: "conflict", status: 409, message: "taken" }));
    await expect(ensureSetupWorkspace(client, input)).resolves.toEqual({ row: workspace, created: false });
  });
});

describe("ensureSetupProject failures", () => {
  it("rethrows the create error when the follow-up read also fails", async () => {
    const createError = new ApiError({ code: "server", status: 500, message: "create failed" });
    api.listProjects.mockResolvedValueOnce([]).mockRejectedValueOnce(new Error("re-read failed"));
    api.createProject.mockRejectedValue(createError);
    await expect(ensureSetupProject(client, "acme", { name: "Launch", identifier: "LAUNCH" })).rejects.toBe(
      createError
    );
  });
});

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { Pod, Project, Workspace } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  currentSetupStep,
  deriveSetupProjectIdentifier,
  deriveSetupSteps,
  EMPTY_SETUP_SNAPSHOT,
  pickDefaultPod,
  pickSetupProject,
  pickSetupWorkspace,
  setupWorkspaceHref,
  validateSetupProjectIdentifier,
  validateSetupProjectName,
} from "./setupChecklist.js";

function workspace(slug: string, role: number): Workspace {
  return {
    id: `00000000-0000-4000-8000-${slug.padStart(12, "0").slice(0, 12)}`,
    name: slug,
    slug,
    logo_url: null,
    total_members: 1,
    role,
  };
}

function project(id: string, createdAt: string, overrides: Partial<Project> = {}): Project {
  return {
    id,
    name: `Project ${id}`,
    identifier: "PRJ",
    sort_order: null,
    logo_props: {},
    member_role: 20,
    intake_count: 0,
    archived_at: null,
    workspace: "w",
    cycle_view: true,
    issue_views_view: true,
    module_view: true,
    page_view: true,
    inbox_view: false,
    is_default: false,
    guest_view_all_features: false,
    project_lead: null,
    network: 2,
    created_at: createdAt,
    updated_at: createdAt,
    created_by: null,
    updated_by: null,
    ...overrides,
  };
}

function pod(id: string, projectId: string, isDefault: boolean): Pod {
  return {
    id,
    name: `PRJ_${id}`,
    description: "",
    is_default: isDefault,
    workspace: "w",
    project: projectId,
    project_identifier: "PRJ",
    created_by: null,
    runner_count: 0,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
}

describe("pickSetupWorkspace", () => {
  it("returns null when the account has no workspace", () => {
    expect(pickSetupWorkspace([])).toBeNull();
  });

  it("skips workspaces where the account is only a guest", () => {
    expect(pickSetupWorkspace([workspace("guest-only", 5)])).toBeNull();
  });

  it("prefers the highest role, then the slug, whatever order the server answers in", () => {
    const rows = [workspace("zeta", 15), workspace("beta", 20), workspace("alpha", 20)];
    expect(pickSetupWorkspace(rows)?.slug).toBe("alpha");
    expect(pickSetupWorkspace([...rows].reverse())?.slug).toBe("alpha");
  });
});

describe("pickSetupProject", () => {
  it("reuses the oldest joined, unarchived project", () => {
    const rows = [
      project("p3", "2026-01-03T00:00:00Z"),
      project("p1", "2026-01-01T00:00:00Z", { archived_at: "2026-01-05T00:00:00Z" }),
      project("p0", "2025-12-01T00:00:00Z", { member_role: null }),
      project("p2", "2026-01-02T00:00:00Z"),
    ];
    expect(pickSetupProject(rows)?.id).toBe("p2");
  });

  it("returns null when nothing qualifies", () => {
    expect(pickSetupProject([project("p0", "2026-01-01T00:00:00Z", { member_role: null })])).toBeNull();
  });
});

describe("pickDefaultPod", () => {
  it("finds the project's default pod and ignores the others", () => {
    const rows = [pod("a", "p1", false), pod("b", "p2", true), pod("c", "p1", true)];
    expect(pickDefaultPod(rows, "p1")?.id).toBe("c");
    expect(pickDefaultPod([pod("a", "p1", false)], "p1")).toBeNull();
  });
});

describe("deriveSetupSteps", () => {
  it("starts at the workspace step on a fresh instance", () => {
    expect(deriveSetupSteps(EMPTY_SETUP_SNAPSHOT)).toEqual([
      { id: "workspace", status: "current" },
      { id: "project", status: "pending" },
      { id: "pod", status: "pending" },
    ]);
    expect(currentSetupStep(EMPTY_SETUP_SNAPSHOT)).toBe("workspace");
  });

  it("resumes at the first step the server state has not satisfied", () => {
    const snapshot = { workspace: workspace("acme", 20), project: null, pod: null };
    expect(currentSetupStep(snapshot)).toBe("project");
    const withProject = { ...snapshot, project: project("p1", "2026-01-01T00:00:00Z") };
    expect(currentSetupStep(withProject)).toBe("pod");
  });

  it("reports completion once the default pod is found", () => {
    const snapshot = {
      workspace: workspace("acme", 20),
      project: project("p1", "2026-01-01T00:00:00Z"),
      pod: pod("d", "p1", true),
    };
    expect(currentSetupStep(snapshot)).toBeNull();
    expect(deriveSetupSteps(snapshot).every((step) => step.status === "done")).toBe(true);
  });
});

describe("project fields", () => {
  it("derives an upper-case code from the name", () => {
    expect(deriveSetupProjectIdentifier("my first-project!")).toBe("MYFIRSTPRO");
    expect(deriveSetupProjectIdentifier("  ")).toBe("");
  });

  it("validates the name and the code", () => {
    expect(validateSetupProjectName(" ")).not.toBeNull();
    expect(validateSetupProjectName("Demo")).toBeNull();
    expect(validateSetupProjectIdentifier("")).not.toBeNull();
    expect(validateSetupProjectIdentifier("AB-C")).not.toBeNull();
    expect(validateSetupProjectIdentifier("ABCDEFGHIJKLM")).not.toBeNull();
    expect(validateSetupProjectIdentifier("DEMO1")).toBeNull();
  });
});

describe("setupWorkspaceHref", () => {
  it("links to the workspace root", () => {
    expect(setupWorkspaceHref("acme-works")).toBe("/acme-works/");
  });

  it("keeps a slug with slashes or backslashes on this site", () => {
    expect(setupWorkspaceHref("/evil.test")).toBe("/%2Fevil.test/");
    expect(setupWorkspaceHref("\\evil.test")).toBe("/%5Cevil.test/");
  });
});

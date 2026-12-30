// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Legacy forwards land inside a workspace (parity/specs/profile.md §5,
// PROF-026; main#670): the reader's current workspace for the
// workspace-less families, the query string and fragment kept, and the
// creation flow when the reader belongs nowhere.
import type { WorkspaceList } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import { CREATE_WORKSPACE_PATH } from "../../../core/session/index.js";
import { legacyCurrentWorkspaceSlug, legacySettingsRedirect } from "./legacyRedirect.js";

function workspace(slug: string): WorkspaceList[number] {
  return { id: `id-${slug}`, name: slug, slug, logo_url: null, total_members: 1, role: 20 };
}

const WORKSPACES: WorkspaceList = [workspace("acme"), workspace("globex")];

describe("legacyCurrentWorkspaceSlug", () => {
  it("prefers the last workspace while the reader still belongs to it", () => {
    expect(legacyCurrentWorkspaceSlug({ lastSlug: "globex", fallbackSlug: "acme", workspaces: WORKSPACES })).toBe(
      "globex"
    );
  });

  it("falls back to the remembered workspace when the last one is gone", () => {
    expect(legacyCurrentWorkspaceSlug({ lastSlug: "initech", fallbackSlug: "acme", workspaces: WORKSPACES })).toBe(
      "acme"
    );
    expect(legacyCurrentWorkspaceSlug({ lastSlug: null, fallbackSlug: "globex", workspaces: WORKSPACES })).toBe(
      "globex"
    );
  });

  it("answers null when neither candidate is a workspace the reader belongs to", () => {
    expect(legacyCurrentWorkspaceSlug({ lastSlug: "initech", fallbackSlug: null, workspaces: WORKSPACES })).toBeNull();
    expect(legacyCurrentWorkspaceSlug({ lastSlug: "acme", fallbackSlug: null, workspaces: undefined })).toBeNull();
  });
});

describe("legacySettingsRedirect", () => {
  const current = { lastSlug: "acme", fallbackSlug: null, workspaces: WORKSPACES };

  it("forwards the bare settings root to the current workspace, keeping the query", () => {
    expect(legacySettingsRedirect("/settings", "", current)).toBe("/acme/settings/account/general/");
    expect(legacySettingsRedirect("/settings/", "?keep=1&other=2", current)).toBe(
      "/acme/settings/account/general/?keep=1&other=2"
    );
  });

  it("forwards the legacy profile settings family per tab", () => {
    expect(legacySettingsRedirect("/settings/profile/security", "", current)).toBe("/acme/settings/account/security/");
    // Only a real tab is forwarded as one.
    expect(legacySettingsRedirect("/settings/profile/bogus-tab-id", "", current)).toBe(
      "/acme/settings/account/general/"
    );
    expect(legacySettingsRedirect("/settings/profile/bogus-tab-id", "?x=1", current)).toBe(
      "/acme/settings/account/general/?x=1"
    );
  });

  it("forwards the older /profile family per tab", () => {
    expect(legacySettingsRedirect("/profile/preferences", "?keep=4", current)).toBe(
      "/acme/settings/account/preferences/?keep=4"
    );
    expect(legacySettingsRedirect("/profile", "", current)).toBe("/acme/settings/account/general/");
  });

  it("carries the fragment onto the tab (main#670)", () => {
    expect(legacySettingsRedirect("/settings/profile/ai-assistant", "?x=1", current, "voice-dictation")).toBe(
      "/acme/settings/account/ai-assistant/?x=1#voice-dictation"
    );
    expect(legacySettingsRedirect("/profile/security", "", current, "#password")).toBe(
      "/acme/settings/account/security/#password"
    );
    // The creation landing takes no fragment: there is no tab to anchor.
    expect(
      legacySettingsRedirect("/settings", "?x=1", { lastSlug: null, fallbackSlug: null, workspaces: [] }, "a")
    ).toBe(CREATE_WORKSPACE_PATH);
  });

  it("sends a reader who belongs nowhere to workspace creation", () => {
    expect(legacySettingsRedirect("/settings", "", { lastSlug: null, fallbackSlug: null, workspaces: [] })).toBe(
      CREATE_WORKSPACE_PATH
    );
  });

  it("answers null outside the families", () => {
    expect(legacySettingsRedirect("/acme/projects/p1", "", current)).toBeNull();
    expect(legacySettingsRedirect("/profile/a/b", "", current)).toBeNull();
    expect(legacySettingsRedirect("/acme/settings/members", "", current)).toBeNull();
    // The workspace families are real routes that forward themselves; this
    // resolver only answers for the workspace-less families.
    expect(legacySettingsRedirect("/globex/settings/account/security", "", current)).toBeNull();
    expect(legacySettingsRedirect("/globex/settings/api-tokens", "", current)).toBeNull();
  });
});

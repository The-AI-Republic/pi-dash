// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { ApiError, type OpenhubApp, type OpenhubAppManifest } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  detailApp,
  filterRelatedApps,
  firstText,
  isManifestNotFound,
  relatedSearchTerm,
  toolActionLabel,
} from "./detail.js";

function row(overrides: Partial<OpenhubApp> = {}): OpenhubApp {
  return { appId: "app-other", slug: "other", name: "Other App", ...overrides };
}

describe("detailApp", () => {
  it("folds manifest identity and the installed row into the card shape", () => {
    const manifest: OpenhubAppManifest = {
      name: "Linear",
      slug: "linear",
      description: "Track issues",
      auth: { type: "oauth2" },
      iconUrl: "https://cdn.example.com/linear.png",
    };
    const app = detailApp({
      appId: "com.linear/linear",
      manifest,
      installedItems: [
        row({
          appId: "com.linear/linear",
          slug: "linear",
          name: "Linear",
          isInstalled: true,
          suggestedAction: "none",
        }),
      ],
      catalogRow: undefined,
    });
    expect(app).toMatchObject({
      appId: "com.linear/linear",
      slug: "linear",
      name: "Linear",
      description: "Track issues",
      authType: "oauth2",
      iconUrl: "https://cdn.example.com/linear.png",
      isInstalled: true,
      suggestedAction: "none",
    });
  });

  it("treats an app absent from the answered installed list as uninstalled", () => {
    const app = detailApp({
      appId: "app-fresh",
      manifest: { name: "Fresh App" },
      installedItems: [row({ appId: "app-other", isInstalled: true, suggestedAction: "none" })],
      catalogRow: row({ appId: "app-fresh", isInstalled: true, suggestedAction: "none" }),
    });
    expect(app.isInstalled).toBe(false);
  });

  it("falls back to the cached catalog row before the installed list lands", () => {
    const app = detailApp({
      appId: "app-pending",
      manifest: { name: "Pending App" },
      installedItems: undefined,
      catalogRow: row({
        appId: "app-pending",
        isInstalled: true,
        suggestedAction: "connect_auth",
        authType: "api_key",
      }),
    });
    expect(app.isInstalled).toBe(true);
    expect(app.suggestedAction).toBe("connect_auth");
    expect(app.authType).toBe("api_key");
  });
});

describe("relatedSearchTerm", () => {
  it("prefers the first category, then the first tag, and null when neither exists", () => {
    expect(relatedSearchTerm({ categories: ["Productivity", "Other"], tags: ["issues"] })).toBe("Productivity");
    expect(relatedSearchTerm({ categories: null, tags: ["issues"] })).toBe("issues");
    expect(relatedSearchTerm({ categories: [], tags: null })).toBeNull();
  });
});

describe("filterRelatedApps", () => {
  const manifest: OpenhubAppManifest = {
    appId: "app-notes",
    categories: ["Productivity", "Notes"],
    tags: ["notes", "writing"],
  };

  it("keeps apps sharing the first category or a tag, excludes self, caps at four", () => {
    const items: OpenhubApp[] = [
      row({ appId: "app-notes", categories: ["Productivity"], tags: ["notes"] }),
      row({ appId: "app-a", categories: ["Productivity"], tags: [] }),
      row({ appId: "app-b", categories: ["CRM"], tags: ["writing"] }),
      row({ appId: "app-c", categories: ["Photos"], tags: ["images"] }),
      row({ appId: "app-d", categories: ["Productivity", "Notes"], tags: [] }),
      row({ appId: "app-e", categories: ["Productivity"], tags: [] }),
      row({ appId: "app-f", categories: ["Productivity"], tags: [] }),
    ];
    expect(filterRelatedApps("app-notes", manifest, items).map((item) => item.appId)).toEqual([
      "app-a",
      "app-b",
      "app-d",
      "app-e",
    ]);
  });

  it("keeps a row without taxonomy because the server answered the category search with it", () => {
    const items = [row({ appId: "app-bare" })];
    expect(filterRelatedApps("app-notes", manifest, items)).toHaveLength(1);
  });

  it("drops a row whose taxonomy shares neither the first category nor a tag", () => {
    const items = [row({ appId: "app-crm", categories: ["CRM"], tags: ["sales"] })];
    expect(filterRelatedApps("app-notes", manifest, items)).toEqual([]);
  });
});

describe("toolActionLabel", () => {
  it("marks read and write actions and passes an unknown kind through", () => {
    expect(toolActionLabel("read")).toBe("Read");
    expect(toolActionLabel("WRITE")).toBe("Write");
    expect(toolActionLabel("read_only")).toBe("Read");
    expect(toolActionLabel("admin")).toBe("admin");
    expect(toolActionLabel(null)).toBeNull();
    expect(toolActionLabel("")).toBeNull();
  });
});

describe("isManifestNotFound", () => {
  it("recognises a 404 ApiError only", () => {
    expect(isManifestNotFound(new ApiError({ status: 404, code: "http", message: "Not found" }))).toBe(true);
    expect(isManifestNotFound(new ApiError({ status: 500, code: "http", message: "Boom" }))).toBe(false);
    expect(isManifestNotFound(new Error("404"))).toBe(false);
  });
});

describe("firstText", () => {
  it("returns the first non-blank string", () => {
    expect(firstText(null, "", "  ", "value", "later")).toBe("value");
    expect(firstText(null, "", undefined)).toBeNull();
  });
});

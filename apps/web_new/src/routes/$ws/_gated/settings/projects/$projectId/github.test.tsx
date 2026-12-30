// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Retired Repository tab address (NEWPIDASH-442): the old /github address
// forwards to the project's General settings page.
import { describe, expect, it } from "vitest";

import { Route } from "./github.js";

describe("github settings route", () => {
  it("redirects the retired address to General settings", () => {
    const beforeLoad = Route.options.beforeLoad;
    if (!beforeLoad) throw new Error("github route has no beforeLoad");
    const params = { ws: "acme", projectId: "223e4567-e89b-12d3-a456-426614174001" };
    let thrown: unknown;
    try {
      beforeLoad({ params } as never);
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(Response);
    const response = thrown as Response;
    expect(response.status).toBe(307);
    expect(response.headers.get("location")).toBe("/acme/settings/projects/223e4567-e89b-12d3-a456-426614174001/");
  });
});

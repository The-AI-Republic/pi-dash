// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Retired modules leaf: the address forwards to the merged Features page
// with an anchor on the modules row, so bookmarks and deep links land on
// the switch they named instead of a 404.
import { isRedirect } from "@tanstack/react-router";
import { describe, expect, it } from "vitest";

import { projectFeatureAnchor } from "../../../../../../../features/project-features/lib/registry.js";
import { Route } from "./modules.js";

const PROJECT_ID = "223e4567-e89b-12d3-a456-426614174001";

function hrefOf(thrown: unknown): string | undefined {
  return (thrown as { options?: { href?: string } }).options?.href;
}

describe("modules settings redirect", () => {
  it("forwards to the Features page anchored on the modules row", () => {
    const beforeLoad = Route.options.beforeLoad;
    if (!beforeLoad) throw new Error("modules redirect has no beforeLoad");
    try {
      beforeLoad({ params: { ws: "acme", projectId: PROJECT_ID } } as never);
    } catch (error) {
      expect(isRedirect(error)).toBe(true);
      expect(hrefOf(error)).toBe(`/acme/settings/projects/${PROJECT_ID}/features#${projectFeatureAnchor("modules")}`);
      return;
    }
    throw new Error("redirect did not fire");
  });

  it("renders nothing of its own", () => {
    expect(Route.options.component).toBeUndefined();
  });
});

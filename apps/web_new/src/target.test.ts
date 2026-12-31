// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import { resolveOpenDashTarget } from "./target";

describe("resolveOpenDashTarget", () => {
  it("selects the desktop bundle only for an exact desktop value", () => {
    expect(resolveOpenDashTarget("desktop")).toBe("desktop");
  });

  it("defaults everything else to the web bundle", () => {
    expect(resolveOpenDashTarget(undefined)).toBe("web");
    expect(resolveOpenDashTarget("")).toBe("web");
    expect(resolveOpenDashTarget("web")).toBe("web");
    expect(resolveOpenDashTarget("DESKTOP")).toBe("web");
  });
});

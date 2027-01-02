// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";
import { RUN_ERROR_SOURCES, RunErrorDiagnostic } from "./issue-agent.js";

describe("RunErrorDiagnostic", () => {
  it("accepts both Open Dash and legacy error sources", () => {
    expect(RUN_ERROR_SOURCES).toContain("opendash_runner");
    expect(RUN_ERROR_SOURCES).toContain("opendash_cloud");

    for (const source of RUN_ERROR_SOURCES) {
      const parsed = RunErrorDiagnostic.parse({
        source,
        source_label: "Open Dash",
        kind: "unknown",
        summary: "failed",
        action: "retry",
      });
      expect(parsed.source).toBe(source);
    }
  });
});

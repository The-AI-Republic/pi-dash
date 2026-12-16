// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import { RUNNER_RELEASE_BASE } from "../../../shared/lib/runnerRelease.js";
import { INSTALL_BLOCKS, INSTALL_PREREQUISITE, WINDOWS_MSI_URL } from "./install.js";

describe("install catalogue", () => {
  it("has the three platform blocks in order", () => {
    expect(INSTALL_BLOCKS.map((block) => block.label)).toEqual([
      "macOS / Linux",
      "Windows (PowerShell)",
      "Windows (MSI)",
    ]);
  });

  it("points every block at the pinned runner release", () => {
    expect(INSTALL_BLOCKS[0]?.command).toContain("install.sh");
    expect(INSTALL_BLOCKS[1]?.command).toContain("install.ps1");
    expect(INSTALL_BLOCKS[2]?.command).toContain("msi");
    expect(INSTALL_BLOCKS[0]?.download).toBeNull();
    expect(INSTALL_BLOCKS[1]?.download).toBeNull();
    expect(INSTALL_BLOCKS[2]?.download).toBe(WINDOWS_MSI_URL);
    expect(INSTALL_BLOCKS[0]?.command).toContain(`${RUNNER_RELEASE_BASE}/install.sh`);
    expect(INSTALL_BLOCKS[1]?.command).toContain(`${RUNNER_RELEASE_BASE}/install.ps1`);
    expect(WINDOWS_MSI_URL.startsWith(`${RUNNER_RELEASE_BASE}/`)).toBe(true);
    for (const block of INSTALL_BLOCKS) expect(block.command).not.toContain("releases/latest");
    expect(WINDOWS_MSI_URL.endsWith(".msi")).toBe(true);
  });

  it("states the PATH and doctor prerequisite", () => {
    expect(INSTALL_PREREQUISITE).toContain("PATH");
    expect(INSTALL_PREREQUISITE).toContain("doctor");
  });
});

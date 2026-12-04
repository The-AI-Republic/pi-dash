/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */

import { readFileSync } from "fs";
import path from "path";
import { describe, expect, it } from "vitest";

import { RUNNER_RELEASE_BASE, RUNNER_RELEASE_TAG } from "@/constants/runner-release";

const WEB_ROOT = path.resolve(__dirname, "../..");

// Every place the app shows a pidash install command or download link.
const INSTALL_SOURCES = [
  "app/(all)/[workspaceSlug]/ai-dev-machines/page.tsx",
  "core/components/onboarding/steps/cli-install/root.tsx",
];

describe("runner release pin", () => {
  it("names one exact runner release tag", () => {
    expect(RUNNER_RELEASE_TAG).toMatch(/^pidash-v\d+\.\d+\.\d+$/);
    expect(RUNNER_RELEASE_BASE).toBe(
      `https://github.com/The-AI-Republic/pi-dash/releases/download/${RUNNER_RELEASE_TAG}`
    );
  });

  it.each(INSTALL_SOURCES)("%s downloads from the pinned release, never releases/latest", (file) => {
    const source = readFileSync(path.join(WEB_ROOT, file), "utf8");
    expect(source).not.toContain("releases/latest");
    expect(source).not.toMatch(/github\.com\/The-AI-Republic\/pi-dash\/releases\//);
    expect(source).toContain("RUNNER_RELEASE_BASE");
  });
});

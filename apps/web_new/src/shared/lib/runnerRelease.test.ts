// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import { RUNNER_RELEASE_BASE, RUNNER_RELEASE_TAG, RUNNER_VERIFY_GUIDE_URL } from "./runnerRelease.js";

describe("runner release pin", () => {
  it("names one exact runner release tag", () => {
    expect(RUNNER_RELEASE_TAG).toMatch(/^pidash-v\d+\.\d+\.\d+$/);
  });

  it("downloads from that tag, never from the latest channel", () => {
    expect(RUNNER_RELEASE_BASE).toBe(
      `https://github.com/The-AI-Republic/pi-dash/releases/download/${RUNNER_RELEASE_TAG}`
    );
    expect(RUNNER_RELEASE_BASE).not.toContain("latest");
  });

  it("points the verify-first guide at the same tag", () => {
    expect(RUNNER_VERIFY_GUIDE_URL).toBe(
      `https://github.com/The-AI-Republic/pi-dash/blob/${RUNNER_RELEASE_TAG}/release/verify/README.md`
    );
  });
});

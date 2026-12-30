// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// End-to-end journey config (UOP-83). Run by rust-api/scripts/journey-run.sh
// against a disposable local stack: the specs read the seeded world from
// JOURNEY_SEED_FILE and drive JOURNEY_BASE_URL. Not part of the smoke CI
// config; playwright.config.ts keeps its own projects and webServers.
import { defineConfig } from "@playwright/test";

const baseURL = process.env["JOURNEY_BASE_URL"] ?? "http://127.0.0.1:3010";

export default defineConfig({
  testDir: "./e2e/journey",
  outputDir: "./dist/e2e-journey-results",
  timeout: 180_000,
  expect: { timeout: 20_000 },
  fullyParallel: false,
  workers: 1,
  retries: 0,
  use: {
    baseURL,
    trace: "off",
    screenshot: "off",
    video: "off",
  },
  projects: [{ name: "journey" }],
});

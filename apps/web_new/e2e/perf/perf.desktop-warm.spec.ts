// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Desktop warm-start budget (NEWFRONT-21, Quality gates): first meaningful
// paint from a warm cache renders in ≤ 500 ms. Self-contained: the desktop
// production bundle (serve.mjs webServer below) with the API mocked, so CI
// needs no backend. A cold load populates the persisted query cache; the
// measured reloads block the issues API, proving the rows come from the
// warm cache and not the network.
//
// The relaunch happens only once the stored payload provably carries the
// issue list (NEWFRONT-886). The persistor writes a debounced, settled-only
// snapshot, so an early snapshot can hold the bootstrap queries alone; the
// byte length says nothing about whether rows survived, and reloading on
// such a payload would only paint the blocked-API error state.
//
// Timing is measured inside the page, not in Node: an init script installed
// before the measured reloads stamps performance.now() (relative to the
// reload's navigation start) the moment the first cached issue row exists.
// Wrapping page.reload() in Date.now() would also time the Playwright round
// trip and the toBeVisible retry backoff, which adds hundreds of noisy
// milliseconds after the rows actually painted. The median of 5 reloads
// keeps one noisy moment from failing the job; the budget stays 500 ms.
import { expect, test } from "@playwright/test";

import { cachedIssueListRows, desktopCachePayload } from "../helpers/desktopCache.js";
import { installApiMocks, PERF_PROJECT_ID, perfIssuesUrl } from "./mocks";

const DESKTOP_URL = process.env["PERF_DESKTOP_URL"] ?? "http://localhost:3022";
const WARM_START_BUDGET_MS = 500;
const WARM_START_SAMPLES = 5;

test("desktop warm start renders cached rows within 500 ms", async ({ page }) => {
  await installApiMocks(page, { issueCount: 3 });

  await page.goto(`${DESKTOP_URL}${perfIssuesUrl()}`);
  const rows = page.getByRole("region", { name: "Issues" }).getByRole("article");
  await expect(rows.first()).toBeVisible();

  // Wait for the debounced cache write before the measured relaunch, and for
  // it to carry this project's rows: without the list entry the reload below
  // can only paint the blocked-API error state.
  await expect
    .poll(async () => cachedIssueListRows(await page.evaluate(desktopCachePayload), PERF_PROJECT_ID), {
      timeout: 15_000,
    })
    .toBeGreaterThan(0);

  // Relaunch with the issues API gone. Rows can only come from the cache.
  await page.unrouteAll();
  await installApiMocks(page, { issueCount: 3, blockIssues: true });

  // Stamp the first cached row from inside the page. addInitScript runs
  // before app code on every navigation, so the observer is already watching
  // when the app mounts and cannot miss the row. It re-installs (and resets
  // the stamp) on each reload below.
  await page.addInitScript(() => {
    const state = window as unknown as { __warmRowsAt?: number };
    state.__warmRowsAt = undefined;
    const selector = '[role="region"][aria-label="Issues"] article';
    const observer = new MutationObserver(() => {
      if (document.querySelector(selector) !== null) {
        state.__warmRowsAt = performance.now();
        observer.disconnect();
      }
    });
    observer.observe(document, { childList: true, subtree: true });
    if (document.querySelector(selector) !== null) {
      state.__warmRowsAt = performance.now();
      observer.disconnect();
    }
  });

  const samples: number[] = [];
  for (let sample = 0; sample < WARM_START_SAMPLES; sample += 1) {
    await page.reload();
    // The "it rendered" gate only: the measured time comes from the page.
    await expect(rows.first()).toBeVisible();
    const warmMs = await page.evaluate(() => (window as unknown as { __warmRowsAt?: unknown }).__warmRowsAt);
    // Fail clearly when the observer missed the row instead of comparing
    // undefined against the budget.
    expect(typeof warmMs).toBe("number");
    samples.push(warmMs as number);
  }
  const ordered = [...samples].sort((a, b) => a - b);
  const median = ordered[Math.floor(ordered.length / 2)] ?? Number.NaN;
  expect(Number.isNaN(median)).toBe(false);
  const rendered = ordered.map((value) => value.toFixed(1)).join(", ");
  console.log(
    `[perf] desktop warm start: samples=[${rendered}] median=${median.toFixed(1)} ms (budget ${WARM_START_BUDGET_MS} ms)`
  );
  expect(median).toBeLessThanOrEqual(WARM_START_BUDGET_MS);
});

// Copyright (c) Open Dash contributors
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
// One sample is noise on a shared runner (PDASHOSS01-447: 409–791 ms for
// the same commit), so the verdict comes from budget.ts over several
// samples: a discarded warm-up reload, the median of the measured reloads
// against the budget, and that median against cold starts timed in the
// same job. Cold and warm samples alternate so a noisy neighbour slows
// both. Each sample is read in the page, from navigation start to the
// frame after the first row enters the DOM, so Playwright's round trips
// and polling are not part of it.
import { expect, test, type Browser, type Page } from "@playwright/test";

import { cachedIssueListRows, desktopCachePayload } from "../helpers/desktopCache.js";
import { evaluateBudget, MAX_WARM_TO_COLD_RATIO, MEASURED_RUNS, WARMUP_RUNS, warmStartBudget } from "./budget";
import { installApiMocks, PERF_PROJECT_ID, perfIssuesUrl } from "./mocks";

const DESKTOP_URL = process.env["PERF_DESKTOP_URL"] ?? "http://localhost:3022";

/**
 * Runs in every document before the app: stamps `__perfFirstRowMs` with
 * the frame after the first issue row is inserted, in ms since navigation
 * start. Shipped by source, so it carries no outside names.
 */
function installFirstRowProbe(): void {
  const state = globalThis as unknown as { __perfFirstRowMs: number | null };
  state.__perfFirstRowMs = null;
  let seen = false;
  const observer = new MutationObserver(() => {
    if (seen || document.querySelector('[aria-label="Issues"] article') === null) return;
    seen = true;
    observer.disconnect();
    requestAnimationFrame(() => {
      state.__perfFirstRowMs = performance.now();
    });
  });
  observer.observe(document, { childList: true, subtree: true });
}

async function firstRowMs(page: Page): Promise<number> {
  await expect(page.getByRole("region", { name: "Issues" }).getByRole("article").first()).toBeVisible();
  const handle = await page.waitForFunction(
    () => (globalThis as unknown as { __perfFirstRowMs: number | null }).__perfFirstRowMs
  );
  return (await handle.jsonValue()) as number;
}

/** One cold start: a fresh profile (no HTTP or query cache) with an instant API. */
async function coldStartMs(browser: Browser): Promise<number> {
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    await page.addInitScript(installFirstRowProbe);
    await installApiMocks(page, { issueCount: 3 });
    await page.goto(`${DESKTOP_URL}${perfIssuesUrl()}`);
    return await firstRowMs(page);
  } finally {
    await context.close();
  }
}

async function warmStartMs(page: Page): Promise<number> {
  await page.reload();
  return firstRowMs(page);
}

const budget = warmStartBudget(process.env);

test(`desktop warm start renders cached rows within ${budget.budgetMs} ms (${budget.mode})`, async ({
  page,
  browser,
}) => {
  await page.addInitScript(installFirstRowProbe);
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

  const warm: number[] = [];
  const cold: number[] = [];
  for (let run = 0; run < WARMUP_RUNS; run++) warm.push(await warmStartMs(page));
  for (let run = 0; run < MEASURED_RUNS; run++) {
    cold.push(await coldStartMs(browser));
    warm.push(await warmStartMs(page));
  }

  const verdict = evaluateBudget({
    samples: warm,
    warmup: WARMUP_RUNS,
    budgetMs: budget.budgetMs,
    baselineSamples: cold,
    maxRatio: MAX_WARM_TO_COLD_RATIO,
  });
  const list = (samples: readonly number[]) => samples.map((ms) => Math.round(ms)).join(", ");
  console.log(
    `[perf] desktop warm start: median ${Math.round(verdict.medianMs)} ms (budget ${budget.budgetMs} ms, ${budget.mode}); ` +
      `warm [${list(warm)}] (first ${WARMUP_RUNS} discarded); cold [${list(cold)}] median ` +
      `${Math.round(verdict.baselineMedianMs ?? Number.NaN)} ms; ratio ${verdict.ratio?.toFixed(2)} (limit ${MAX_WARM_TO_COLD_RATIO})`
  );
  expect(verdict.failures).toEqual([]);
});

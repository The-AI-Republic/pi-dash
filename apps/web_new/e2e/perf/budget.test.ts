// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The warm-start gate must survive a shared CI runner's noise without
// hiding a real regression (PDASHOSS01-447): one slow sample may not fail
// it, a consistent slowdown must.
import { describe, expect, it } from "vitest";

import {
  CI_WARM_START_BUDGET_MS,
  discardWarmup,
  evaluateBudget,
  MAX_WARM_TO_COLD_RATIO,
  median,
  STRICT_WARM_START_BUDGET_MS,
  warmStartBudget,
} from "./budget";

describe("median", () => {
  it("takes the middle sample of an odd count, whatever the order", () => {
    expect(median([900, 410, 430])).toBe(430);
  });

  it("averages the two middle samples of an even count", () => {
    expect(median([400, 500, 410, 490])).toBe(450);
  });

  it("does not reorder the caller's array", () => {
    const samples = [3, 1, 2];
    median(samples);
    expect(samples).toEqual([3, 1, 2]);
  });

  it("refuses an empty sample set instead of returning NaN", () => {
    expect(() => median([])).toThrow(/no samples/);
  });
});

describe("discardWarmup", () => {
  it("drops the leading warm-up samples", () => {
    expect(discardWarmup([1200, 420, 430], 1)).toEqual([420, 430]);
  });

  it("refuses to discard every sample", () => {
    expect(() => discardWarmup([420], 1)).toThrow(/warm-up/);
  });
});

describe("evaluateBudget", () => {
  const cold = [600, 610, 590, 620, 605];

  it("passes a healthy run", () => {
    const verdict = evaluateBudget({
      samples: [700, 430, 420, 440, 425, 435],
      warmup: 1,
      budgetMs: 500,
      baselineSamples: cold,
      maxRatio: 1,
    });
    expect(verdict.failures).toEqual([]);
    expect(verdict.pass).toBe(true);
    expect(verdict.medianMs).toBe(430);
    expect(verdict.measured).toEqual([430, 420, 440, 425, 435]);
  });

  it("ignores the warm-up sample even when it is far over budget", () => {
    const verdict = evaluateBudget({ samples: [2000, 430, 420, 440, 425, 435], warmup: 1, budgetMs: 500 });
    expect(verdict.pass).toBe(true);
  });

  it("does not fail on a single slow outlier among the measured runs", () => {
    const verdict = evaluateBudget({
      samples: [700, 430, 732, 440, 425, 435],
      warmup: 1,
      budgetMs: 500,
      baselineSamples: cold,
      maxRatio: 1,
    });
    expect(verdict.pass).toBe(true);
    expect(verdict.medianMs).toBe(435);
  });

  it("fails a consistent regression over the absolute budget", () => {
    // The healthy run above with 400 ms added to every sample.
    const verdict = evaluateBudget({ samples: [1100, 830, 820, 840, 825, 835], warmup: 1, budgetMs: 750 });
    expect(verdict.pass).toBe(false);
    expect(verdict.failures.join("\n")).toMatch(/median 830 ms over the 750 ms budget/);
  });

  it("fails when the cached path is slower than the uncached baseline", () => {
    // Under the absolute budget, but the cache no longer pays for itself.
    const verdict = evaluateBudget({
      samples: [900, 700, 690, 710, 705, 695],
      warmup: 1,
      budgetMs: 750,
      baselineSamples: cold,
      maxRatio: 1,
    });
    expect(verdict.pass).toBe(false);
    expect(verdict.ratio).toBeCloseTo(700 / 605, 5);
    expect(verdict.failures.join("\n")).toMatch(/1\.16× the cold-start median/);
  });

  it("scales the relative check with the runner: a uniformly slow runner passes it", () => {
    const slow = 1.6;
    const verdict = evaluateBudget({
      samples: [700, 430, 420, 440, 425, 435].map((ms) => ms * slow),
      warmup: 1,
      budgetMs: 750,
      baselineSamples: cold.map((ms) => ms * slow),
      maxRatio: 1,
    });
    expect(verdict.pass).toBe(true);
  });

  it("requires a ratio limit with a baseline and the reverse", () => {
    expect(() => evaluateBudget({ samples: [1, 2], warmup: 1, budgetMs: 500, baselineSamples: cold })).toThrow(
      /baseline/
    );
    expect(() => evaluateBudget({ samples: [1, 2], warmup: 1, budgetMs: 500, maxRatio: 1 })).toThrow(/baseline/);
  });
});

describe("warmStartBudget", () => {
  it("keeps the strict 500 ms Quality gates budget on a dedicated runner", () => {
    expect(warmStartBudget({ PERF_STRICT: "1" })).toEqual({ mode: "strict", budgetMs: STRICT_WARM_START_BUDGET_MS });
    expect(STRICT_WARM_START_BUDGET_MS).toBe(500);
  });

  it("uses the CI-calibrated budget otherwise", () => {
    expect(warmStartBudget({})).toEqual({ mode: "shared", budgetMs: CI_WARM_START_BUDGET_MS });
    expect(warmStartBudget({ PERF_STRICT: "0" }).mode).toBe("shared");
  });

  it("lets the ratio gate fail a healthy hosted run slowed by 400 ms on the cached path", () => {
    // Hosted-runner medians (Dec 2026): warm ~600 ms, cold 690-880 ms.
    const healthy = { warm: 600, cold: 690 };
    expect(healthy.warm / healthy.cold).toBeLessThanOrEqual(MAX_WARM_TO_COLD_RATIO);
    expect((healthy.warm + 400) / healthy.cold).toBeGreaterThan(MAX_WARM_TO_COLD_RATIO);
    expect((healthy.warm + 400) / 880).toBeGreaterThan(MAX_WARM_TO_COLD_RATIO);
    expect(STRICT_WARM_START_BUDGET_MS).toBeLessThan(CI_WARM_START_BUDGET_MS);
  });
});

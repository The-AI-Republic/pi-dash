// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Warm-start budget arithmetic (PDASHOSS01-447). One wall-clock sample on
// a shared CI runner swings from ~410 ms to ~790 ms with no code change,
// so a single reload against a fixed 500 ms flapped on PRs that never
// touched the frontend. The gate now judges a set of samples:
//
// - a warm-up reload is discarded (first-relaunch compile and cache costs);
// - the median of the measured reloads is held to an absolute budget, so
//   one slow outlier cannot fail it but a consistent slowdown does;
// - the warm median is also compared with a cold-start median measured in
//   the same job on the same machine. That ratio cancels runner speed: a
//   slow VM slows both paths, a regression on the cached path slows one.
//
// On hosted runners the ratio is the sharp check and the absolute ceiling
// only catches gross slowdowns: in-page medians are steady within one job
// (about +/-10 ms) but differ between VMs, so any tight absolute number
// would flap again. The Quality gates page's strict 500 ms stays the budget
// for a dedicated perf runner (PERF_STRICT=1).
// Pure functions only: the spec measures, this module decides, and the
// unit tests pin the decision.

/** Quality gates budget: first meaningful paint from a warm cache. */
export const STRICT_WARM_START_BUDGET_MS = 500;

/**
 * Ceiling for the warm-start median on shared hosted runners. Hosted
 * runners measured in-page medians of 590-620 ms (Dec 2026) and single
 * wall-clock reloads up to ~790 ms on slower VMs; this keeps headroom for
 * those and still fails a start that has grown by about half.
 */
export const CI_WARM_START_BUDGET_MS = 1000;

/**
 * Ceiling for warm median / cold median: the cached path must stay faster
 * than a cold start with an instant API. Healthy hosted runs measured
 * 0.68-0.87 (the cold start varies more between VMs than the warm one).
 * 400 ms more on the cached path pushes a healthy run past 1.
 */
export const MAX_WARM_TO_COLD_RATIO = 1;

/** Reloads discarded before measuring. */
export const WARMUP_RUNS = 1;

/** Reloads (and cold starts) the median is taken over. Odd, so it is a real sample. */
export const MEASURED_RUNS = 7;

export function median(samples: readonly number[]): number {
  if (samples.length === 0) throw new Error("median: no samples");
  const sorted = [...samples].sort((a, b) => a - b);
  const middle = Math.floor(sorted.length / 2);
  if (sorted.length % 2 === 1) return sorted[middle] as number;
  return ((sorted[middle - 1] as number) + (sorted[middle] as number)) / 2;
}

export function discardWarmup(samples: readonly number[], warmup: number): number[] {
  if (warmup >= samples.length) {
    throw new Error(`discardWarmup: ${samples.length} sample(s) cannot cover ${warmup} warm-up run(s)`);
  }
  return samples.slice(warmup);
}

export interface BudgetInput {
  /** Every warm sample in order, warm-up runs first. */
  samples: readonly number[];
  warmup: number;
  budgetMs: number;
  /** Cold-start samples from the same job; give with `maxRatio`. */
  baselineSamples?: readonly number[];
  maxRatio?: number;
}

export interface BudgetVerdict {
  pass: boolean;
  /** Warm samples the verdict used (warm-up removed). */
  measured: number[];
  medianMs: number;
  baselineMedianMs?: number;
  ratio?: number;
  failures: string[];
}

function formatMs(ms: number): string {
  return `${Math.round(ms)} ms`;
}

export function evaluateBudget(input: BudgetInput): BudgetVerdict {
  const { baselineSamples, maxRatio } = input;
  if ((baselineSamples === undefined) !== (maxRatio === undefined)) {
    throw new Error("evaluateBudget: a baseline and a ratio limit go together");
  }
  const measured = discardWarmup(input.samples, input.warmup);
  const medianMs = median(measured);
  const failures: string[] = [];
  if (medianMs > input.budgetMs) {
    failures.push(`warm start median ${formatMs(medianMs)} over the ${formatMs(input.budgetMs)} budget`);
  }
  const verdict: BudgetVerdict = { pass: false, measured, medianMs, failures };
  if (baselineSamples !== undefined && maxRatio !== undefined) {
    const baselineMedianMs = median(baselineSamples);
    const ratio = medianMs / baselineMedianMs;
    verdict.baselineMedianMs = baselineMedianMs;
    verdict.ratio = ratio;
    if (ratio > maxRatio) {
      failures.push(
        `warm start median ${formatMs(medianMs)} is ${ratio.toFixed(2)}× the cold-start median ` +
          `${formatMs(baselineMedianMs)} (limit ${maxRatio}×)`
      );
    }
  }
  verdict.pass = failures.length === 0;
  return verdict;
}

export interface WarmStartBudget {
  mode: "strict" | "shared";
  budgetMs: number;
}

/** Strict on a dedicated perf runner (PERF_STRICT=1), calibrated elsewhere. */
export function warmStartBudget(env: Readonly<Record<string, string | undefined>>): WarmStartBudget {
  return env["PERF_STRICT"] === "1"
    ? { mode: "strict", budgetMs: STRICT_WARM_START_BUDGET_MS }
    : { mode: "shared", budgetMs: CI_WARM_START_BUDGET_MS };
}

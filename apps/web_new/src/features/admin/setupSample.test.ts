// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { AgentRun, Runner } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  deriveSampleView,
  isFinalRunStatus,
  pickSampleRunners,
  readSampleResult,
  SAMPLE_START_FAILED_MESSAGE,
  sampleFailureMessage,
  sampleStartRefusalMessage,
} from "./setupSample.js";

function runner(overrides: Partial<Runner>): Runner {
  return {
    id: "r",
    name: "runner",
    status: "online",
    revoked_at: null,
    paused_at: null,
    ...overrides,
  } as Runner;
}

const RESULT = { file_name: "hello-pidash.txt", content: "Hello from Open Dash!", sha256: "ab12", verified: true };

function run(overrides: Partial<AgentRun>): AgentRun {
  return { id: "run", status: "running", error: "", error_code: "", done_payload: null, ...overrides } as AgentRun;
}

describe("pickSampleRunners", () => {
  it("keeps connected runners only, online before busy, then by name", () => {
    const rows = [
      runner({ id: "1", name: "zed", status: "busy" }),
      runner({ id: "2", name: "off", status: "offline" }),
      runner({ id: "3", name: "gone", status: "online", revoked_at: "2026-01-01T00:00:00Z" }),
      runner({ id: "4", name: "held", status: "online", paused_at: "2026-01-01T00:00:00Z" }),
      runner({ id: "5", name: "beta", status: "online" }),
      runner({ id: "6", name: "alpha", status: "online", paused_at: undefined }),
    ];
    expect(pickSampleRunners(rows).map((row) => row.id)).toEqual(["6", "5", "1"]);
  });
});

describe("readSampleResult", () => {
  it("reads a well-formed result and ignores anything else", () => {
    expect(readSampleResult(run({ done_payload: { sample_result: RESULT } }))).toEqual(RESULT);
    expect(readSampleResult(run({ done_payload: { sample_result: { content: "x" } } }))).toBeNull();
    expect(readSampleResult(run({ done_payload: null }))).toBeNull();
  });
});

describe("deriveSampleView", () => {
  it("is running until the run settles", () => {
    expect(isFinalRunStatus("assigned")).toBe(false);
    for (const status of ["completed", "failed", "cancelled", "refused", "blocked"] as const) {
      expect(isFinalRunStatus(status)).toBe(true);
    }
    expect(deriveSampleView(run({ status: "assigned" }), undefined)).toEqual({ kind: "running", status: "assigned" });
  });

  it("is verified only when the run passed and the issue reached a completed state", () => {
    const passed = run({ status: "completed", done_payload: { sample_result: RESULT } });
    expect(deriveSampleView(passed, undefined).kind).toBe("running");
    expect(deriveSampleView(passed, "completed")).toEqual({ kind: "verified", result: RESULT });
    expect(deriveSampleView(passed, "unstarted")).toEqual({ kind: "unconfirmed" });
    expect(deriveSampleView(passed, null)).toEqual({ kind: "unconfirmed" });
  });

  it("is unconfirmed when a completed run reports no verified result (an older runner)", () => {
    expect(deriveSampleView(run({ status: "completed" }), "completed")).toEqual({ kind: "unconfirmed" });
    const unverified = run({ status: "completed", done_payload: { sample_result: { ...RESULT, verified: false } } });
    expect(deriveSampleView(unverified, "completed")).toEqual({ kind: "unconfirmed" });
  });

  it("explains a failed run by its failure reason", () => {
    // The server keeps the runner's reason in failure_reason; error_code stays empty.
    const rejected = run({ status: "failed", failure_reason: "sample_rejected" });
    expect(deriveSampleView(rejected, undefined)).toEqual({ kind: "failed", message: sampleFailureMessage(rejected) });
    expect(sampleFailureMessage(rejected)).toMatch(/supported version/);
    expect(sampleFailureMessage(run({ status: "failed", failure_reason: "sample_verification_failed" }))).toMatch(
      /did not find the expected file/
    );
    expect(sampleFailureMessage(run({ status: "cancelled" }))).toBe("The sample run was cancelled.");
    expect(sampleFailureMessage(run({ status: "failed", error: "boom" }))).toMatch(/boom/);
    expect(sampleFailureMessage(run({ status: "refused" }))).toBe("The sample run did not finish.");
    expect(sampleFailureMessage(run({ status: "blocked" }))).toMatch(/blocked/);
  });
});

describe("sampleStartRefusalMessage", () => {
  it("maps known refusal codes and falls back for the rest", () => {
    expect(sampleStartRefusalMessage("runner_offline")).toMatch(/not connected/);
    expect(sampleStartRefusalMessage("runner_paused")).toMatch(/paused/);
    expect(sampleStartRefusalMessage("runner_outdated")).toMatch(/too old to run the sample safely/);
    expect(sampleStartRefusalMessage("sample_running_elsewhere")).toMatch(/already running on another runner/);
    expect(sampleStartRefusalMessage("something_new")).toBe(SAMPLE_START_FAILED_MESSAGE);
    expect(sampleStartRefusalMessage(null)).toBe(SAMPLE_START_FAILED_MESSAGE);
  });
});

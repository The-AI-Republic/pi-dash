// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Runs presentation helpers (NEWFRONT-545). Page parsing, executor labels,
// diagnostics fallbacks, transcript narration, result summary and time
// formatting each keep one tested definition.
import type { AgentRun, RunErrorDiagnostic, RunEvent, Runner } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  errorKindLabel,
  errorSourceTone,
  eventNarrative,
  eventTime,
  executorLabel,
  executorTone,
  hasFailure,
  pageLabel,
  parseRunsPage,
  resultJson,
  resultSummary,
  runExecutorLabel,
  runsHref,
  runsPageSearch,
  startedLabel,
} from "./runsModel.js";

const run = (overrides: Partial<AgentRun> = {}): AgentRun =>
  ({
    executor_kind: "local_runner",
    done_payload: null,
    error: "",
    started_at: "2024-01-02T03:04:05Z",
    created_at: "2024-01-01T00:00:00Z",
    ...overrides,
  }) as AgentRun;

const event = (overrides: Partial<RunEvent> = {}): RunEvent =>
  ({ id: 1, seq: 1, kind: "run/started", payload: {}, created_at: "2024-01-01T00:00:00Z", ...overrides }) as RunEvent;

describe("parseRunsPage", () => {
  it("reads positive integers from strings and numbers", () => {
    expect(parseRunsPage({ page: "2" })).toBe(2);
    expect(parseRunsPage({ page: 3 })).toBe(3);
    expect(parseRunsPage({ page: "4.9" })).toBe(4);
  });

  it("falls back to page one for absent, malformed and non-positive values", () => {
    expect(parseRunsPage({})).toBe(1);
    expect(parseRunsPage({ page: "abc" })).toBe(1);
    expect(parseRunsPage({ page: 0 })).toBe(1);
    expect(parseRunsPage({ page: -3 })).toBe(1);
    expect(parseRunsPage({ page: {} })).toBe(1);
  });
});

describe("runsPageSearch", () => {
  it("omits page one and keeps later pages", () => {
    expect(runsPageSearch(1)).toEqual({});
    expect(runsPageSearch(0)).toEqual({});
    expect(runsPageSearch(2)).toEqual({ page: 2 });
  });

  it("labels the footer", () => {
    expect(pageLabel(2, 5)).toBe("Page 2 of 5");
  });

  it("builds list and run addresses with the page query only after page one", () => {
    expect(runsHref("/acme/runners", 1)).toBe("/acme/runners/runs");
    expect(runsHref("/acme/runners", 3)).toBe("/acme/runners/runs?page=3");
    expect(runsHref("/acme/runners", 1, "run-1")).toBe("/acme/runners/runs/run-1");
    expect(runsHref("/acme/runners", 2, "run 1")).toBe("/acme/runners/runs/run%201?page=2");
  });
});

describe("executor presentation", () => {
  it("separates the cloud agent from every local executor", () => {
    expect(executorLabel("cloud_agent")).toBe("Cloud agent run (retired)");
    expect(executorLabel("local_runner")).toBe("Local runner");
    expect(executorLabel("managed_runner")).toBe("Open Dash Agent");
    expect(executorTone("cloud_agent")).toBe("accent");
    expect(executorTone("managed_runner")).toBe("neutral");
  });
});

describe("failure helpers", () => {
  it("treats only non-empty error text as a failure", () => {
    expect(hasFailure(run({ error: "boom" }))).toBe(true);
    expect(hasFailure(run())).toBe(false);
  });

  it("maps known diagnostic kinds and keeps unknown tokens", () => {
    expect(errorKindLabel("agent_authentication")).toBe("Sign-in failed");
    expect(errorKindLabel("agent_model_access")).toBe("Model unavailable");
    expect(errorKindLabel("runner_registration")).toBe("Runner enrollment");
    expect(errorKindLabel("runner_lifecycle")).toBe("Runner state");
    expect(errorKindLabel("agent_stalled")).toBe("Agent made no progress");
    expect(errorKindLabel("unknown")).toBe("Unclassified");
    expect(errorKindLabel("future_kind")).toBe("future_kind");
  });

  it("maps the failure-taxonomy kinds (PDASHOSS01-183) to human labels", () => {
    expect(errorKindLabel("agent_quota")).toBe("Provider quota");
    expect(errorKindLabel("agent_rate_limit")).toBe("Provider rate limit");
    expect(errorKindLabel("provider_server_error")).toBe("Provider server error");
    expect(errorKindLabel("provider_network")).toBe("Provider network");
    expect(errorKindLabel("runner_network")).toBe("Runner network");
    expect(errorKindLabel("agent_context_overflow")).toBe("Context overflow");
    expect(errorKindLabel("agent_missing_executable")).toBe("Agent CLI missing");
    expect(errorKindLabel("agent_missing_config")).toBe("Agent config missing");
    expect(errorKindLabel("agent_unsupported_version")).toBe("Agent version unsupported");
    expect(errorKindLabel("agent_output")).toBe("Agent output unusable");
    expect(errorKindLabel("agent_crash")).toBe("Agent crashed");
    expect(errorKindLabel("workspace_setup")).toBe("Workspace setup");
    expect(errorKindLabel("git_auth")).toBe("Git authentication");
    expect(errorKindLabel("max_turns")).toBe("Turn limit");
    expect(errorKindLabel("internal")).toBe("Internal");
    // Taxonomy tokens must not leak verbatim
    for (const k of [
      "agent_quota",
      "agent_rate_limit",
      "provider_server_error",
      "provider_network",
      "runner_network",
      "agent_context_overflow",
      "agent_missing_executable",
      "agent_missing_config",
      "agent_unsupported_version",
      "agent_output",
      "agent_crash",
      "workspace_setup",
      "git_auth",
      "max_turns",
    ]) {
      expect(errorKindLabel(k)).not.toBe(k);
    }
  });

  it("tones every error source", () => {
    const sources: RunErrorDiagnostic["source"][] = [
      "agent",
      "opendash_runner",
      "opendash_cloud",
      "pidash_runner",
      "pidash_cloud",
      "unknown",
    ];
    expect(sources.map(errorSourceTone)).toEqual(["warning", "accent", "accent", "accent", "accent", "neutral"]);
  });
});

describe("eventNarrative", () => {
  it("expands non-blank agent messages", () => {
    expect(eventNarrative(event({ kind: "agent/message", payload: { text: "hello" } }))).toBe("hello");
  });

  it("hides other kinds, blank text and non-string text", () => {
    expect(eventNarrative(event({ kind: "run/started", payload: { text: "hello" } }))).toBeNull();
    expect(eventNarrative(event({ kind: "agent/message", payload: { text: "   " } }))).toBeNull();
    expect(eventNarrative(event({ kind: "agent/message", payload: { text: 42 } }))).toBeNull();
  });
});

describe("result helpers", () => {
  it("surfaces the cloud summary only for cloud runs", () => {
    expect(resultSummary(run({ executor_kind: "cloud_agent", done_payload: { summary: "done" } }))).toBe("done");
    expect(resultSummary(run({ executor_kind: "local_runner", done_payload: { summary: "done" } }))).toBeNull();
    expect(resultSummary(run({ executor_kind: "cloud_agent", done_payload: { summary: " " } }))).toBeNull();
    expect(resultSummary(run({ executor_kind: "cloud_agent", done_payload: null }))).toBeNull();
    expect(resultSummary(run({ executor_kind: "cloud_agent", done_payload: { summary: 3 } }))).toBeNull();
  });

  it("serializes the raw payload with indentation", () => {
    expect(resultJson({ answer: 42 })).toBe('{\n  "answer": 42\n}');
  });
});

describe("time helpers", () => {
  it("prefers the started time and falls back to creation", () => {
    expect(startedLabel(run())).toBe(new Date("2024-01-02T03:04:05Z").toLocaleString());
    expect(startedLabel(run({ started_at: null }))).toBe(new Date("2024-01-01T00:00:00Z").toLocaleString());
  });

  it("formats event clock times", () => {
    expect(eventTime("2024-01-01T00:00:00Z")).toBe(new Date("2024-01-01T00:00:00Z").toLocaleTimeString());
  });
});

describe("run executor label from the runner", () => {
  const machine = { id: "m-1", label: "Work laptop", host_label: "rich-mbp" };
  const engine = { id: "r-engine", name: "builtin-x", provisioning: "desktop_bundled", dev_machine_detail: machine };
  const own = { id: "r-own", name: "codex-1", provisioning: "manual", dev_machine_detail: machine };
  const runners = [engine, own] as unknown as Runner[];

  it("names a run on an engine by its machine", () => {
    expect(runExecutorLabel({ executor_kind: "local_runner", runner: "r-engine" }, runners)).toBe(
      "Open Dash Agent · Work laptop"
    );
    expect(runExecutorLabel({ executor_kind: "managed_runner", runner: "r-engine" }, runners)).toBe(
      "Open Dash Agent · Work laptop"
    );
  });

  it("falls back to the kind label for own-agent, unknown or unassigned runners", () => {
    expect(runExecutorLabel({ executor_kind: "local_runner", runner: "r-own" }, runners)).toBe("Local runner");
    expect(runExecutorLabel({ executor_kind: "local_runner", runner: "gone" }, runners)).toBe("Local runner");
    expect(runExecutorLabel({ executor_kind: "managed_runner", runner: null }, undefined)).toBe("Open Dash Agent");
    expect(runExecutorLabel({ executor_kind: "cloud_agent", runner: null }, runners)).toBe("Cloud agent run (retired)");
  });
});

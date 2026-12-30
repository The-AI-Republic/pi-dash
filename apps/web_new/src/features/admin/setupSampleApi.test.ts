// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { AgentRun, ApiClient } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import { sampleIssueStateQueryOptions, sampleRunQueryOptions, setupSampleKeys } from "./setupSampleApi.js";

const SCOPE = { workspaceId: "w", workspaceSlug: "acme", projectId: "p" };
const client = {} as ApiClient;

describe("sample queries", () => {
  it("keys the issue-state read by run, so a new run never reuses an earlier verdict", () => {
    const first = sampleIssueStateQueryOptions(client, SCOPE, "issue", { id: "run-1" } as AgentRun);
    const second = sampleIssueStateQueryOptions(client, SCOPE, "issue", { id: "run-2" } as AgentRun);
    expect(first.queryKey).toEqual(setupSampleKeys.issueState("issue", "run-1"));
    expect(first.queryKey).not.toEqual(second.queryKey);
  });

  it("never polls or refetches on focus (ADM-069)", () => {
    const options = sampleRunQueryOptions(client, "run-1");
    expect(options.refetchInterval).toBeUndefined();
    expect(options.refetchOnWindowFocus).toBe(false);
    expect(options.refetchOnReconnect).toBe(false);
  });
});

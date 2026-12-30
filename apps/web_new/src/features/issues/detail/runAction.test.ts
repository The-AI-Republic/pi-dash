// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The state-aware run control (NEWPIDASH-306): every workflow-state
// group maps to one label and one write, and the Start/Rework target
// resolves to the project's In Progress state.
import { describe, expect, it } from "vitest";

import {
  AGENT_FINISHED_GROUPS,
  AGENT_RUNNING_GROUPS,
  ISSUE_RUN_ACTION_LABELS,
  selectInProgressStateId,
  selectIssueRunAction,
} from "./runAction.js";

describe("selectIssueRunAction", () => {
  it("offers an extra run without a state change while an agent runs", () => {
    for (const group of ["started", "review", "test"]) {
      expect(selectIssueRunAction(group)).toBe("extra");
    }
    expect(AGENT_RUNNING_GROUPS).toEqual(["started", "review", "test"]);
  });

  it("offers rework back to In Progress for finished issues", () => {
    for (const group of ["completed", "cancelled"]) {
      expect(selectIssueRunAction(group)).toBe("rework");
    }
    expect(AGENT_FINISHED_GROUPS).toEqual(["completed", "cancelled"]);
  });

  it("starts a run by moving to In Progress for everything else", () => {
    for (const group of ["backlog", "unstarted", "triage", "", null, undefined]) {
      expect(selectIssueRunAction(group)).toBe("start");
    }
  });
});

describe("ISSUE_RUN_ACTION_LABELS", () => {
  it("names each action for the row", () => {
    expect(ISSUE_RUN_ACTION_LABELS).toEqual({
      start: "Start Run",
      extra: "Start Extra Run",
      rework: "Rework",
    });
  });
});

describe("selectInProgressStateId", () => {
  it("prefers the state named In Progress", () => {
    expect(
      selectInProgressStateId([
        { id: "started-1", name: "Doing", group: "started" },
        { id: "progress-1", name: "In Progress", group: "started" },
      ])
    ).toBe("progress-1");
  });

  it("falls back to the first started-group state when renamed", () => {
    expect(
      selectInProgressStateId([
        { id: "todo-1", name: "Todo", group: "unstarted" },
        { id: "doing-1", name: "Doing", group: "started" },
      ])
    ).toBe("doing-1");
  });

  it("returns null when the project offers no running state", () => {
    expect(selectInProgressStateId([{ id: "done-1", name: "Done", group: "completed" }])).toBe(null);
    expect(selectInProgressStateId([])).toBe(null);
  });
});

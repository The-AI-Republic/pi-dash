// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { GroupedIssueRow, IssueListItem } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  FLAT_GROUP_TITLE,
  creationDisabledForGroup,
  quickAddDisabledReason,
  defaultGroupTitle,
  flatSection,
  groupTitle,
  groupedSections,
  mergeGroupedPage,
  normalizeGroupedRow,
  orderGroupKeys,
  sectionHasMore,
  sectionNextCursor,
  sectionPrefill,
  serverGroupBy,
  stateWorkflowOrder,
} from "./grouping.js";

function row(id: string, sequence = 1): IssueListItem {
  return {
    id,
    name: `Issue ${sequence}`,
    state_id: null,
    sort_order: 1,
    completed_at: null,
    priority: "none",
    sequence_id: sequence,
    project_id: "project",
    parent_id: null,
    cycle_id: null,
    module_ids: [],
    label_ids: [],
    assignee_ids: [],
    sub_issues_count: 0,
    attachment_count: 0,
    link_count: 0,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    created_by: null,
    updated_by: null,
    is_draft: false,
    archived_at: null,
  };
}

describe("serverGroupBy", () => {
  it.each([
    ["state", "state_id"],
    ["priority", "priority"],
    ["labels", "labels__id"],
    ["assignees", "assignees__id"],
    ["cycle", "cycle_id"],
    ["module", "issue_module__module_id"],
    ["project", "project_id"],
    ["team_project", "project_id"],
    ["created_by", "created_by"],
    ["state_detail.group", "state__group"],
    ["target_date", "target_date"],
  ])("maps %s to %s", (dimension, expected) => {
    expect(serverGroupBy(dimension)).toBe(expected);
  });

  it("returns null for flat and unknown dimensions", () => {
    expect(serverGroupBy(null)).toBeNull();
    expect(serverGroupBy("start_date")).toBeNull();
  });

  it("folds a team-project bucket's plain project id into the row shape", () => {
    const grouped = normalizeGroupedRow({ ...row("one"), project_id: "project-one" }, "team_project");
    expect(grouped.project_id).toBe("project-one");
  });
});

describe("group titles and ordering", () => {
  it("uses the flat title the oracle names", () => {
    expect(flatSection([], 0).title).toBe(FLAT_GROUP_TITLE);
  });

  it.each([
    ["urgent", "Urgent"],
    ["high", "High"],
    ["medium", "Medium"],
    ["low", "Low"],
    ["none", "None"],
  ])("titles priority %s", (key, title) => {
    expect(defaultGroupTitle("priority", key)).toBe(title);
  });

  it.each([
    ["backlog", "Backlog"],
    ["unstarted", "Unstarted"],
    ["started", "Started"],
    ["review", "Review"],
    ["test", "Test"],
    ["completed", "Completed"],
    ["cancelled", "Canceled"],
  ])("titles state group %s", (key, title) => {
    expect(defaultGroupTitle("state_detail.group", key)).toBe(title);
  });

  it("titles a target-date bucket as a readable day", () => {
    expect(defaultGroupTitle("target_date", "2026-12-01")).toBe("Dec 1, 2026");
    expect(groupTitle("2026-12-02", new Map(), { dimension: "target_date" })).toBe("Dec 2, 2026");
    expect(defaultGroupTitle("target_date", "None")).toBe("None");
  });

  it("prefers resolved names, then fixed titles, then the raw key", () => {
    const names = new Map([["id-1", "Doing"]]);
    expect(groupTitle("id-1", names)).toBe("Doing");
    expect(groupTitle("None", names)).toBe("None");
    expect(groupTitle("high", names, { dimension: "priority" })).toBe("High");
    expect(groupTitle("id-2", names, { dimension: "labels" })).toBe("id-2");
    expect(groupTitle("id-3", names, { titleFallback: "Fallback" })).toBe("Fallback");
  });

  it("keeps named keys in order with None last", () => {
    expect(orderGroupKeys(["None", "b", "a", "None"])).toEqual(["b", "a", "None", "None"]);
  });

  it("puts known keys in the explicit order, unknown keys after them and None last (NEWPIDASH-39)", () => {
    expect(
      orderGroupKeys(["todo", "None", "stray", "backlog", "done"], ["backlog", "todo", "missing", "done"])
    ).toEqual(["backlog", "todo", "done", "stray", "None"]);
  });

  it("orders states by workflow group, then by sequence inside a group (NEWPIDASH-39)", () => {
    expect(
      stateWorkflowOrder([
        { id: "todo", group: "unstarted", sequence: 25000 },
        { id: "done", group: "completed", sequence: 1 },
        { id: "doing-late", group: "started", sequence: 90000 },
        { id: "backlog", group: "backlog", sequence: 50000 },
        { id: "doing-early", group: "started", sequence: 10 },
        { id: "cancelled", group: "cancelled", sequence: 0 },
        { id: "review", group: "review", sequence: 70000 },
        { id: "test", group: "test", sequence: 80000 },
      ])
    ).toEqual(["backlog", "todo", "doing-early", "doing-late", "review", "test", "done", "cancelled"]);
  });

  it("sorts a group outside the workflow first and keeps ties stable (NEWPIDASH-39)", () => {
    expect(
      stateWorkflowOrder([
        { id: "todo", group: "unstarted", sequence: 9 },
        { id: "triage", group: "triage", sequence: 1 },
        { id: "first", group: "started", sequence: 5 },
        { id: "second", group: "started", sequence: 5 },
      ])
    ).toEqual(["triage", "todo", "first", "second"]);
  });

  it("disables creation only for creator grouping", () => {
    expect(creationDisabledForGroup("created_by")).toBe(true);
    expect(creationDisabledForGroup("state")).toBe(false);
    expect(creationDisabledForGroup(null)).toBe(false);
  });

  it("gates quick-add on permission, cycle state, the view flag, workflow and grouping", () => {
    const base = { canEdit: true, completedCycle: false, enableQuickAdd: true, groupBy: null };
    expect(quickAddDisabledReason(base)).toBeUndefined();
    expect(quickAddDisabledReason({ ...base, canEdit: false })).toBe("New work items are read-only for you");
    expect(quickAddDisabledReason({ ...base, completedCycle: true })).toBe("This cycle is complete");
    expect(quickAddDisabledReason({ ...base, completedModule: true })).toBe("This module is complete");
    expect(quickAddDisabledReason({ ...base, enableQuickAdd: false })).toBe("Quick add is off in this view");
    expect(quickAddDisabledReason({ ...base, workflowBlockedReason: "Workflow blocks this state" })).toBe(
      "Workflow blocks this state"
    );
    expect(quickAddDisabledReason({ ...base, groupBy: "created_by" })).toBe("Creation is off in this grouping");
  });
});

describe("grouped sections", () => {
  it("orders buckets, filters empties and titles them", () => {
    const sections = groupedSections(
      {
        results: {
          None: { results: [row("none")], total_results: 1 },
          high: { results: [row("high")], total_results: 2 },
          low: { results: [row("low")], total_results: 0 },
        },
      },
      new Map(),
      { showEmptyGroups: false, dimension: "priority" }
    );
    expect(sections.map((section) => [section.key, section.title, section.value])).toEqual([
      ["high", "High", "high"],
      ["None", "None", null],
    ]);
    expect(sections[0]?.total).toBe(2);
  });

  it("keeps empty buckets when the display flag is on", () => {
    const sections = groupedSections({ results: { todo: { results: [], total_results: 0 } } }, new Map(), {
      showEmptyGroups: true,
      dimension: "state",
    });
    expect(sections.map((section) => section.key)).toEqual(["todo"]);
  });

  it("orders state sections by the explicit workflow order, not the envelope's (NEWPIDASH-39)", () => {
    const sections = groupedSections(
      {
        results: {
          todo: { results: [row("t")], total_results: 1 },
          backlog: { results: [row("b")], total_results: 1 },
          done: { results: [], total_results: 0 },
          started: { results: [row("s")], total_results: 1 },
        },
      },
      new Map([
        ["backlog", "Backlog"],
        ["todo", "Todo"],
        ["started", "In Progress"],
        ["done", "Done"],
      ]),
      { showEmptyGroups: true, dimension: "state", order: ["backlog", "todo", "started", "done"] }
    );
    expect(sections.map((section) => section.title)).toEqual(["Backlog", "Todo", "In Progress", "Done"]);
  });

  it("folds m2m join keys back into arrays and defaults absent arrays", () => {
    const grouped: GroupedIssueRow = {
      ...row("one"),
      label_ids: undefined,
      assignee_ids: undefined,
      module_ids: undefined,
      labels__id: "label-1",
      assignees__id: "member-1",
      issue_module__module_id: "module-1",
    };
    expect(normalizeGroupedRow(grouped, "labels")).toMatchObject({
      label_ids: ["label-1"],
      assignee_ids: ["member-1"],
      module_ids: ["module-1"],
    });
    expect(normalizeGroupedRow({ ...grouped, labels__id: null }, "labels").label_ids).toEqual([]);
    expect(normalizeGroupedRow({ ...grouped, labels__id: undefined, assignee_ids: ["kept"] }, "labels")).toMatchObject({
      label_ids: [],
      assignee_ids: ["kept"],
    });
  });

  it("merges pages without duplicating rows and keeps totals fresh", () => {
    const current = [
      { key: "a", title: "A", rows: [row("1"), row("2")], total: 4, value: "a" },
      { key: "None", title: "None", rows: [], total: 0, value: null },
    ];
    const incoming = [
      { key: "a", title: "A", rows: [row("2"), row("3")], total: 5, value: "a" },
      { key: "b", title: "B", rows: [row("4")], total: 1, value: "b" },
    ];
    const merged = mergeGroupedPage(current, incoming);
    expect(merged.map((section) => section.key)).toEqual(["a", "b", "None"]);
    expect(merged[0]?.rows.map((entry) => entry.id)).toEqual(["1", "2", "3"]);
    expect(merged[0]?.total).toBe(5);
  });

  it("merges a later page into the explicit order (NEWPIDASH-39)", () => {
    const current = [{ key: "todo", title: "Todo", rows: [row("1")], total: 1, value: "todo" }];
    const incoming = [{ key: "backlog", title: "Backlog", rows: [row("2")], total: 1, value: "backlog" }];
    expect(mergeGroupedPage(current, incoming, ["backlog", "todo"]).map((section) => section.key)).toEqual([
      "backlog",
      "todo",
    ]);
  });

  it("reports paging state and its next cursor", () => {
    const section = { key: "a", title: "A", rows: [row("1")], total: 51, value: "a" };
    expect(sectionHasMore(section)).toBe(true);
    expect(sectionNextCursor(section, 50)).toBe("50:0:0");
    const done = { ...section, total: 1 };
    expect(sectionHasMore(done)).toBe(false);
    expect(sectionNextCursor(done, 50)).toBeNull();
    expect(sectionNextCursor({ ...section, rows: [] }, 50)).toBe("50:0:0");
  });
});

describe("sectionPrefill", () => {
  const section = { key: "value", title: "Value", rows: [], total: 0, value: "value" };

  it.each([
    ["state", { state_id: "value" }],
    ["priority", { priority: "value" }],
    ["labels", { label_ids: ["value"] }],
    ["assignees", { assignee_ids: ["value"] }],
    ["cycle", { cycle_id: "value" }],
    ["module", { module_ids: ["value"] }],
    ["target_date", { target_date: "value" }],
    ["project", {}],
    ["created_by", {}],
  ])("maps %s grouping to its create field", (dimension, expected) => {
    expect(sectionPrefill(dimension, section)).toEqual(expected);
  });

  it("returns nothing for flat and None buckets", () => {
    expect(sectionPrefill(null, section)).toEqual({});
    expect(sectionPrefill("state", { ...section, value: null })).toEqual({});
  });
});

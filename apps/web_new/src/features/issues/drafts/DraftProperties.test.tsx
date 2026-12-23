// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Draft block property strip (parity/specs/issues.md §12, ISS-138): the
// inline pickers write one field each, conditional pickers follow the
// project's features, and the due day reads overdue.

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import type { DraftIssue, ProjectDetails } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { edition } from "../../../core/edition/index.js";
import { WORKFLOW_FLAG } from "../edition/flags.js";
import { registerEditionIssuesProviders, resetEditionIssuesProviders } from "../edition/providers.js";
import { DraftProperties, stateGroupOf } from "./DraftProperties.js";

const SLUG = "acme";
const PROJECT = "223e4567-e89b-12d3-a456-426614174001";
const STATE = "323e4567-e89b-12d3-a456-426614174002";
const DEFAULT_STATE = "423e4567-e89b-12d3-a456-426614174003";
const ESTIMATE = "823e4567-e89b-12d3-a456-426614174007";

const pickers = vi.hoisted(() => ({
  calls: [] as Array<Record<string, unknown>>,
}));

const toasts = vi.hoisted(() => ({ notifySuccess: vi.fn(), notifyError: vi.fn() }));
vi.mock("../../../shared/shell/index.js", () => toasts);

vi.mock("../../../shared/pickers/index.js", () => {
  const stub = (name: string) => (props: Record<string, unknown>) => {
    pickers.calls.push({ name, ...props });
    return <button type="button">{name}</button>;
  };
  return {
    CyclePicker: stub("cycle"),
    EstimatePicker: stub("estimate"),
    MemberPicker: stub("member"),
    ModulePicker: stub("module"),
    PriorityPicker: stub("priority"),
    StatePicker: stub("state"),
  };
});

vi.mock("../../../shared/pickers/reference.js", () => ({
  usePickerStates: vi.fn(),
}));

vi.mock("../dropdowns/DatePicker.js", () => ({
  DatePicker: (props: Record<string, unknown>) => {
    pickers.calls.push({ name: "date", ...props });
    return <button type="button">date</button>;
  },
}));

vi.mock("../labels/LabelPicker.js", () => ({
  LabelPicker: (props: Record<string, unknown>) => {
    pickers.calls.push({ name: "label", ...props });
    return <button type="button">label</button>;
  },
}));

vi.mock("../labels/api.js", () => ({ useLabels: vi.fn() }));

vi.mock("../dropdowns/weekStart.js", () => ({ useWeekStart: () => 0 }));

import { usePickerStates } from "../../../shared/pickers/reference.js";
import { useLabels } from "../labels/api.js";

const states = vi.mocked(usePickerStates);
const labelRead = vi.mocked(useLabels);

function draft(overrides: Partial<DraftIssue> = {}): DraftIssue {
  return {
    id: "draft-1",
    name: "Half written",
    state_id: STATE,
    sort_order: 1,
    completed_at: null,
    priority: "high",
    start_date: "2026-02-01",
    target_date: "2020-01-01",
    project_id: PROJECT,
    parent_id: null,
    cycle_id: null,
    module_ids: [],
    label_ids: ["label-1"],
    assignee_ids: ["user-1"],
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    created_by: "user-1",
    updated_by: null,
    type_id: null,
    description_html: "",
    ...overrides,
  } as DraftIssue;
}

function project(overrides: Partial<ProjectDetails> = {}): ProjectDetails {
  return {
    id: PROJECT,
    name: "Atlas",
    identifier: "PAR",
    member_role: 20,
    module_view: false,
    cycle_view: false,
    estimate: null,
    ...overrides,
  } as unknown as ProjectDetails;
}

function stubClient(): void {
  createAppClient("https://api.test", (async (url: string) => {
    const body = url.endsWith("/auth/get-csrf-token/") ? { csrf_token: "csrf" } : {};
    return { status: 200, url, headers: { get: () => null }, text: async () => JSON.stringify(body) };
  }) as never);
}

function renderStrip(row = draft(), properties = project(), editable = true) {
  pickers.calls = [];
  const onWrite = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const result = render(
    <QueryClientProvider client={queryClient}>
      <DraftProperties workspaceSlug={SLUG} draft={row} project={properties} editable={editable} onWrite={onWrite} />
    </QueryClientProvider>
  );
  return { ...result, onWrite, calls: pickers.calls };
}

beforeEach(() => {
  toasts.notifySuccess.mockReset();
  toasts.notifyError.mockReset();
  labelRead.mockReturnValue({ data: [] } as never);
});

afterEach(() => {
  resetAppClient();
  resetEditionIssuesProviders();
  delete edition.flags[WORKFLOW_FLAG];
});

const REFUSED = "523e4567-e89b-12d3-a456-426614174004";

describe("stateGroupOf", () => {
  it("finds the group of the draft's state", () => {
    expect(stateGroupOf([{ id: STATE, group: "completed" }], STATE)).toBe("completed");
  });

  it("answers null without a state or a read", () => {
    expect(stateGroupOf([{ id: STATE, group: "completed" }], null)).toBeNull();
    expect(stateGroupOf(undefined, STATE)).toBeNull();
    expect(stateGroupOf([{ id: "other", group: "started" }], STATE)).toBeNull();
  });
});

describe("DraftProperties", () => {
  it("renders the always-on strip and writes each pick as its own field", () => {
    states.mockReturnValue({ data: [{ id: STATE, group: "started" }] } as never);
    stubClient();
    const { onWrite, calls } = renderStrip(draft({ start_date: "2026-02-01", target_date: "2026-02-10" }));
    const state = calls.find((call) => call.name === "state")!;
    (state["onChange"] as (id: string) => void)("state-2");
    expect(onWrite).toHaveBeenCalledWith({ state_id: "state-2" });
    const priority = calls.find((call) => call.name === "priority")!;
    (priority["onChange"] as (value: string) => void)("low");
    expect(onWrite).toHaveBeenCalledWith({ priority: "low" });
    const label = calls.find((call) => call.name === "label")!;
    (label["onChange"] as (ids: string[]) => void)(["label-2"]);
    expect(onWrite).toHaveBeenCalledWith({ label_ids: ["label-2"] });
    const member = calls.find((call) => call.name === "member")!;
    (member["onChange"] as (ids: string[]) => void)(["user-2"]);
    expect(onWrite).toHaveBeenCalledWith({ assignee_ids: ["user-2"] });
    const start = calls.find((call) => call.name === "date" && call.label === "Start date")!;
    (start["onChange"] as (date: string | null) => void)("2026-02-03");
    expect(onWrite).toHaveBeenCalledWith({ start_date: "2026-02-03", target_date: "2026-02-10" });
    const due = calls.find((call) => call.name === "date" && call.label === "Due date")!;
    (due["onChange"] as (date: string | null) => void)(null);
    expect(onWrite).toHaveBeenCalledWith({ start_date: "2026-02-01", target_date: null });
  });

  it("scopes every project picker to the draft's own project and preloads names", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip();
    for (const name of ["state", "label", "member"]) {
      const picker = calls.find((call) => call.name === name)!;
      expect(picker["workspaceSlug"]).toBe(SLUG);
      expect(picker["projectId"]).toBe(PROJECT);
    }
    expect(calls.find((call) => call.name === "state")?.["preload"]).toBe(true);
    expect(calls.find((call) => call.name === "member")?.["preload"]).toBe(true);
    expect(labelRead).toHaveBeenCalledWith(SLUG, PROJECT, true);
  });

  it("leaves the state picker plain in the community build (ISS-233)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    registerEditionIssuesProviders({
      workflowRules: { refusal: () => ({ reason: "no rule should be asked" }) },
    });
    const { calls } = renderStrip();
    expect(calls.find((call) => call.name === "state")?.["optionGate"]).toBeUndefined();
  });

  it("greys the draft's refused states when the workflow is on (ISS-233)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    edition.flags[WORKFLOW_FLAG] = true;
    registerEditionIssuesProviders({
      workflowRules: { refusal: ({ toStateId }) => (toStateId === REFUSED ? { reason: "Parked here" } : null) },
    });
    const { calls } = renderStrip(draft({ state_id: STATE }));
    const gate = calls.find((call) => call.name === "state")?.["optionGate"] as (option: {
      id: string;
    }) => { disabled: boolean; reason?: string } | undefined;
    expect(gate({ id: REFUSED })).toEqual({ disabled: true, reason: "Parked here" });
    expect(gate({ id: STATE })).toEqual({ disabled: false });
  });

  it("bounds each calendar by the stored counterpart day", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ start_date: "2026-02-01", target_date: "2026-02-10" }));
    const start = calls.find((call) => call.name === "date" && call.label === "Start date")!;
    expect(start["max"]).toBe("2026-02-10");
    const due = calls.find((call) => call.name === "date" && call.label === "Due date")!;
    expect(due["min"]).toBe("2026-02-01");
  });

  it("writes a due pick against a missing start day", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { onWrite, calls } = renderStrip(draft({ start_date: null, target_date: null }));
    const due = calls.find((call) => call.name === "date" && call.label === "Due date")!;
    (due["onChange"] as (date: string | null) => void)("2026-02-10");
    expect(onWrite).toHaveBeenCalledWith({ start_date: null, target_date: "2026-02-10" });
    expect(toasts.notifyError).not.toHaveBeenCalled();
  });

  it("refuses an inverted date pick with a notice and keeps the old dates", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { onWrite, calls } = renderStrip(draft({ start_date: "2026-02-01", target_date: "2026-02-10" }));
    const start = calls.find((call) => call.name === "date" && call.label === "Start date")!;
    (start["onChange"] as (date: string | null) => void)("2026-02-11");
    expect(onWrite).not.toHaveBeenCalled();
    expect(toasts.notifyError).toHaveBeenCalledWith("Couldn't save the dates", expect.any(String));
    const due = calls.find((call) => call.name === "date" && call.label === "Due date")!;
    (due["onChange"] as (date: string | null) => void)("2026-01-31");
    expect(onWrite).not.toHaveBeenCalled();
    expect(toasts.notifyError).toHaveBeenCalledTimes(2);
  });

  it("names the chosen labels on the trigger once they resolve", () => {
    states.mockReturnValue({ data: [] } as never);
    labelRead.mockReturnValue({
      data: [
        { id: "label-1", name: "Mine" },
        { id: "label-2", name: "Theirs" },
      ],
    } as never);
    stubClient();
    const { calls } = renderStrip(draft({ label_ids: ["label-1", "label-2"] }));
    const trigger = calls.find((call) => call.name === "label")?.["trigger"] as React.ReactElement<{
      children: Array<React.ReactElement<{ children: unknown }>>;
      disabled: boolean;
    }>;
    expect(trigger.props.children[0]?.props.children).toBe("Mine, Theirs");
    expect(trigger.props.disabled).toBe(false);
  });

  it("counts the selection on the trigger while names are pending", () => {
    states.mockReturnValue({ data: [] } as never);
    labelRead.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ label_ids: ["label-1"] }));
    const trigger = calls.find((call) => call.name === "label")?.["trigger"] as React.ReactElement<{
      children: Array<React.ReactElement<{ children: unknown }>>;
    }>;
    expect(trigger.props.children[0]?.props.children).toBe("1 selected");
  });

  it("prompts for labels on the trigger with no selection", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ label_ids: [] }));
    const trigger = calls.find((call) => call.name === "label")?.["trigger"] as React.ReactElement<{
      children: Array<React.ReactElement<{ children: unknown }>>;
    }>;
    expect(trigger.props.children[0]?.props.children).toBe("Labels");
  });

  it("locks the labels trigger for a guest", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft(), project(), false);
    const trigger = calls.find((call) => call.name === "label")?.["trigger"] as React.ReactElement<{
      disabled: boolean;
    }>;
    expect(trigger.props.disabled).toBe(true);
  });

  it("marks each control for reading surfaces in strip order", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { container } = renderStrip(
      draft({ module_ids: ["module-1"], cycle_id: "cycle-1", estimate_point: ESTIMATE }),
      project({ module_view: true, cycle_view: true, estimate: ESTIMATE })
    );
    const hooks = [...container.querySelectorAll("[data-draft-property]")].map((node) =>
      node.getAttribute("data-draft-property")
    );
    expect(hooks).toEqual(["state", "priority", "labels", "start", "due", "assignees", "modules", "cycle", "estimate"]);
  });

  it("passes an unknown priority through as none", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ priority: "bogus" as never }));
    expect(calls.find((call) => call.name === "priority")?.["value"]).toBe("none");
  });

  it("adds module, cycle and estimate pickers only when the project enables them", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const off = renderStrip();
    expect(off.calls.some((call) => call.name === "module")).toBe(false);
    expect(off.calls.some((call) => call.name === "cycle")).toBe(false);
    expect(off.calls.some((call) => call.name === "estimate")).toBe(false);
    off.unmount();
    const on = renderStrip(
      draft({ module_ids: ["module-1"], cycle_id: "cycle-1", estimate_point: ESTIMATE }),
      project({ module_view: true, cycle_view: true, estimate: ESTIMATE })
    );
    const module = on.calls.find((call) => call.name === "module")!;
    (module["onChange"] as (ids: string[]) => void)(["module-2"]);
    expect(on.onWrite).toHaveBeenCalledWith({ module_ids: ["module-2"] });
    const cycle = on.calls.find((call) => call.name === "cycle")!;
    (cycle["onChange"] as (id: string | null) => void)(null);
    expect(on.onWrite).toHaveBeenCalledWith({ cycle_id: null });
    const estimate = on.calls.find((call) => call.name === "estimate")!;
    expect(estimate["value"]).toBe(ESTIMATE);
    (estimate["onChange"] as (id: string | null) => void)("point-2");
    expect(on.onWrite).toHaveBeenCalledWith({ estimate_point: "point-2" });
  });

  it("shows the estimate picker from the project link alone", () => {
    // EST-018: gating reads the project row, never the systems list — the
    // control mounts as soon as the link is set, even before any points
    // resolve. The picker itself renders the empty-system row.
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ estimate_point: ESTIMATE }), project({ estimate: ESTIMATE }));
    const estimate = calls.find((call) => call.name === "estimate");
    expect(estimate).toBeDefined();
    expect(estimate?.["value"]).toBe(ESTIMATE);
    // A stored point preloads the list that names it on first paint.
    expect(estimate?.["preload"]).toBe(true);
  });

  it("preloads only the attached cycle and modules so each names itself (DRAFT-018/019)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const attached = renderStrip(
      draft({ module_ids: ["module-1"], cycle_id: "cycle-1" }),
      project({ module_view: true, cycle_view: true })
    );
    expect(attached.calls.find((call) => call.name === "module")?.["preload"]).toBe(true);
    expect(attached.calls.find((call) => call.name === "cycle")?.["preload"]).toBe(true);
    attached.unmount();

    const empty = renderStrip(
      draft({ module_ids: [], cycle_id: null }),
      project({ module_view: true, cycle_view: true })
    );
    // Nothing attached: the list stays lazy and reads on open.
    expect(empty.calls.find((call) => call.name === "module")?.["preload"]).toBe(false);
    expect(empty.calls.find((call) => call.name === "cycle")?.["preload"]).toBe(false);
  });

  it("hides the estimate picker for a project without a point scale", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ estimate_point: ESTIMATE }), project({ estimate: null }));
    expect(calls.some((call) => call.name === "estimate")).toBe(false);
  });

  it("shows each project-feature picker from its own flag alone (DRAFT-017-019)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const row = draft({ module_ids: ["module-1"], cycle_id: "cycle-1", estimate_point: ESTIMATE });
    const names = (properties: ProjectDetails) => {
      const { calls, unmount } = renderStrip(row, properties);
      const mounted = calls.map((call) => call.name as string);
      unmount();
      return mounted;
    };
    // Each flag mounts exactly its own picker; a stored value never
    // forces a control the project does not offer.
    expect(names(project({ cycle_view: true }))).toContain("cycle");
    expect(names(project({ cycle_view: true }))).not.toContain("module");
    expect(names(project({ cycle_view: true }))).not.toContain("estimate");
    expect(names(project({ module_view: true }))).toContain("module");
    expect(names(project({ module_view: true }))).not.toContain("cycle");
    expect(names(project({ module_view: true }))).not.toContain("estimate");
    expect(names(project({ estimate: ESTIMATE }))).toContain("estimate");
    expect(names(project({ estimate: ESTIMATE }))).not.toContain("cycle");
    expect(names(project({ estimate: ESTIMATE }))).not.toContain("module");
  });

  it("scopes the project-feature pickers to the draft's own project (DRAFT-018-019)", () => {
    // Spec §7: the cycle and module lists are UI-scoped to the draft's
    // project, so options from another project are never offered.
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(
      draft({ module_ids: ["module-1"], cycle_id: "cycle-1", estimate_point: ESTIMATE }),
      project({ module_view: true, cycle_view: true, estimate: ESTIMATE })
    );
    for (const name of ["module", "cycle", "estimate"]) {
      const picker = calls.find((call) => call.name === name)!;
      expect(picker["workspaceSlug"]).toBe(SLUG);
      expect(picker["projectId"]).toBe(PROJECT);
    }
    expect(calls.find((call) => call.name === "module")?.["multiple"]).toBe(true);
    expect(calls.find((call) => call.name === "module")?.["value"]).toEqual(["module-1"]);
    expect(calls.find((call) => call.name === "cycle")?.["value"]).toBe("cycle-1");
  });

  it("replaces the whole module set on every pick, down to empty (DRAFT-019)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { onWrite, calls } = renderStrip(
      draft({ module_ids: ["module-1", "module-2"] }),
      project({ module_view: true })
    );
    const picker = calls.find((call) => call.name === "module")!;
    const next = ["module-3"];
    (picker["onChange"] as (ids: string[]) => void)(next);
    next.push("module-4");
    expect(onWrite).toHaveBeenCalledWith({ module_ids: ["module-3"] });
    (picker["onChange"] as (ids: string[]) => void)([]);
    expect(onWrite).toHaveBeenCalledWith({ module_ids: [] });
  });

  it("attaches a cycle pick and clears the estimate back to null (DRAFT-017-018)", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { onWrite, calls } = renderStrip(
      draft({ cycle_id: null, estimate_point: ESTIMATE }),
      project({ cycle_view: true, estimate: ESTIMATE })
    );
    const cycle = calls.find((call) => call.name === "cycle")!;
    (cycle["onChange"] as (id: string | null) => void)("cycle-2");
    expect(onWrite).toHaveBeenCalledWith({ cycle_id: "cycle-2" });
    const estimate = calls.find((call) => call.name === "estimate")!;
    (estimate["onChange"] as (id: string | null) => void)(null);
    expect(onWrite).toHaveBeenCalledWith({ estimate_point: null });
  });

  it("shows a numeric estimate point as its string value", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ estimate_point: 3 }), project({ estimate: ESTIMATE }));
    expect(calls.find((call) => call.name === "estimate")?.["value"]).toBe("3");
  });

  it("reads a null estimate point as no value", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { calls } = renderStrip(draft({ estimate_point: null }), project({ estimate: ESTIMATE }));
    expect(calls.find((call) => call.name === "estimate")?.["value"]).toBeNull();
    expect(calls.find((call) => call.name === "estimate")?.["preload"]).toBe(false);
  });

  it("reads a row that carries no estimate column as no value", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const row = draft();
    delete (row as { estimate_point?: unknown }).estimate_point;
    const { calls } = renderStrip(row, project({ estimate: ESTIMATE }));
    expect(calls.find((call) => call.name === "estimate")?.["value"]).toBeNull();
  });

  it("keeps every picker locked for a guest and for a project-less draft", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const guest = renderStrip(draft(), project(), false);
    expect(guest.calls.every((call) => call["disabled"] === true)).toBe(true);
    guest.unmount();
    const homeless = renderStrip(draft({ project_id: null }), undefined);
    expect(homeless.calls.every((call) => call["disabled"] === true)).toBe(true);
  });

  it("reads the project default state while the draft holds none", () => {
    states.mockReturnValue({
      data: [
        { id: STATE, group: "unstarted" },
        { id: DEFAULT_STATE, group: "unstarted" },
      ],
    } as never);
    stubClient();
    const { calls } = renderStrip(draft({ state_id: null }), project({ default_state: DEFAULT_STATE }));
    expect(calls.find((call) => call.name === "state")?.["value"]).toBe(DEFAULT_STATE);
  });

  it("keeps the overdue tone off an unset draft state even with a default", () => {
    states.mockReturnValue({ data: [{ id: DEFAULT_STATE, group: "unstarted" }] } as never);
    stubClient();
    const { container } = renderStrip(
      draft({ state_id: null, target_date: "2000-01-01" }),
      project({ default_state: DEFAULT_STATE })
    );
    expect(container.querySelector(".text-\\(--danger\\)")).toBeNull();
  });

  it("flags an overdue due day in the danger colour", () => {
    states.mockReturnValue({ data: [{ id: STATE, group: "started" }] } as never);
    stubClient();
    const { container } = renderStrip(draft({ target_date: "2000-01-01" }));
    expect(container.querySelector(".text-\\(--danger\\)")).not.toBeNull();
  });

  it("does not flag a completed draft's passed due day", () => {
    states.mockReturnValue({ data: [{ id: STATE, group: "completed" }] } as never);
    stubClient();
    const { container } = renderStrip(draft({ target_date: "2000-01-01" }));
    expect(container.querySelector(".text-\\(--danger\\)")).toBeNull();
  });

  it("stops clicks and double-clicks from reaching the block's edit handler", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    const { getByTestId } = renderStrip();
    const strip = getByTestId("draft-properties");
    const click = new MouseEvent("click", { bubbles: true });
    const dblclick = new MouseEvent("dblclick", { bubbles: true });
    const clickSpy = vi.fn();
    const dblSpy = vi.fn();
    strip.addEventListener("click", clickSpy);
    strip.addEventListener("dblclick", dblSpy);
    strip.dispatchEvent(click);
    strip.dispatchEvent(dblclick);
    expect(clickSpy).toHaveBeenCalledTimes(1);
    expect(dblSpy).toHaveBeenCalledTimes(1);
  });

  it("appends the caller's class", () => {
    states.mockReturnValue({ data: [] } as never);
    stubClient();
    pickers.calls = [];
    const queryClient = new QueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <DraftProperties
          workspaceSlug={SLUG}
          draft={draft()}
          project={project()}
          editable
          onWrite={vi.fn()}
          className="extra"
        />
      </QueryClientProvider>
    );
    expect(screen.getByTestId("draft-properties").className).toContain("extra");
  });
});

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Issue Execution-tab rules (parity/specs/project-settings-general.md
// §PSET-009): prefill, the budget shaper, client validation, the write
// payload and the stage shapes. Moved from the General tab, which keeps
// only identity and repository rules.

import { describe, expect, it } from "vitest";

import type { ProjectSettingsDetail } from "@open-dash/api-client";
import {
  budgetOnSave,
  buildIssueExecutionPayload,
  cadenceSeconds,
  cadenceLabel,
  CADENCE_OPTIONS,
  cappedBudgetOf,
  CUSTOM_CADENCE_LABEL,
  CUSTOM_CADENCE_VALUE,
  DEFAULT_MAX_TICKS,
  INFINITE_MAX_TICKS,
  issueExecutionFormFrom,
  reseatIssueExecutionForm,
  selectCadence,
  shapeBudget,
  stagesChanged,
  stagesFrom,
  validateIssueExecutionFields,
  type IssueExecutionFormValues,
} from "./rules.js";

const STORED: ProjectSettingsDetail = {
  id: "223e4567-e89b-12d3-a456-426614174001",
  created_at: "2026-01-02T03:04:05Z",
  updated_at: "2026-02-03T04:05:06Z",
  created_by: null,
  updated_by: null,
  deleted_at: null,
  workspace: "123e4567-e89b-12d3-a456-426614174000",
  name: "Website relaunch",
  description: "Public site work",
  description_text: null,
  description_html: null,
  network: 2,
  identifier: "WEB",
  default_assignee: null,
  project_lead: null,
  emoji: null,
  icon_prop: null,
  module_view: true,
  cycle_view: false,
  issue_views_view: true,
  page_view: false,
  intake_view: true,
  inbox_view: false,
  is_time_tracking_enabled: false,
  is_issue_type_enabled: false,
  is_default: false,
  guest_view_all_features: false,
  members_can_edit_states: false,
  cover_image: null,
  cover_image_asset: null,
  cover_image_url: null,
  estimate: null,
  archive_in: 0,
  close_in: 0,
  logo_props: { in_use: "emoji", emoji: { value: "🌱" } },
  default_state: null,
  archived_at: null,
  timezone: "Europe/Lisbon",
  external_source: null,
  external_id: null,
  repo_url: "https://github.com/acme/site",
  base_branch: "develop",
  is_favorite: false,
  sort_order: null,
  member_role: null,
  anchor: null,
  members: [],
  next_work_item_sequence: 1,
  agent_executor_options: [{ kind: "local_runner", available: true, reason_code: "" }],
  default_agent_executor: "cloud_agent",
  agent_ticking_enabled: true,
  agent_default_max_ticks: 7,
  agent_default_interval_seconds: 21_600,
  agent_review_default_interval_seconds: 21_600,
  agent_test_default_interval_seconds: 21_600,
};

function values(overrides: Partial<IssueExecutionFormValues> = {}): IssueExecutionFormValues {
  return { ...issueExecutionFormFrom(STORED), ...overrides };
}

describe("issueExecutionFormFrom", () => {
  it("prefills the execution policy from the stored row", () => {
    expect(issueExecutionFormFrom(STORED)).toMatchObject({
      ticking: true,
      budget: "7",
      noCap: false,
      lastCappedBudget: "7",
      cadence: "21600",
      stagesMode: "auto",
      reviewStage: true,
      testStage: true,
    });
  });

  it("reads an uncapped row as blank with no remembered cap", () => {
    const form = issueExecutionFormFrom({
      ...STORED,
      agent_default_max_ticks: -1,
      agent_default_interval_seconds: 999,
    });
    expect(form.budget).toBe("");
    expect(form.noCap).toBe(true);
    expect(form.lastCappedBudget).toBe(String(DEFAULT_MAX_TICKS));
    expect(form.cadence).toBe(CUSTOM_CADENCE_VALUE);
  });

  it("marks a custom cadence for an out-of-band rhythm", () => {
    const form = issueExecutionFormFrom({ ...STORED, agent_default_interval_seconds: 14_400 });
    expect(form.cadence).toBe(CUSTOM_CADENCE_VALUE);
  });
});

describe("cappedBudgetOf", () => {
  it("keeps a real cap and treats a zero or sentinel as uncapped", () => {
    expect(cappedBudgetOf({ agent_default_max_ticks: 3 })).toBe(3);
    expect(cappedBudgetOf({ agent_default_max_ticks: 0 })).toBeNull();
    expect(cappedBudgetOf({ agent_default_max_ticks: INFINITE_MAX_TICKS })).toBeNull();
  });
});

describe("reseatIssueExecutionForm", () => {
  it("keeps the typed cap when the saved row is uncapped", () => {
    const saved = { ...STORED, agent_default_max_ticks: INFINITE_MAX_TICKS };
    const form = reseatIssueExecutionForm(saved, { lastCappedBudget: "7" });
    expect(form.noCap).toBe(true);
    expect(form.budget).toBe("");
    expect(form.lastCappedBudget).toBe("7");
  });

  it("takes the saved cap and falls back for a blank or unusable memory", () => {
    expect(
      reseatIssueExecutionForm({ ...STORED, agent_default_max_ticks: 4 }, { lastCappedBudget: "9" })
    ).toMatchObject({
      budget: "4",
      noCap: false,
      lastCappedBudget: "4",
    });
    const saved = { ...STORED, agent_default_max_ticks: INFINITE_MAX_TICKS };
    expect(reseatIssueExecutionForm(saved, { lastCappedBudget: " " }).lastCappedBudget).toBe(String(DEFAULT_MAX_TICKS));
    expect(reseatIssueExecutionForm(saved, { lastCappedBudget: "0" }).lastCappedBudget).toBe(String(DEFAULT_MAX_TICKS));
  });
});

describe("cadence", () => {
  it("selects a preset only for its exact stored seconds", () => {
    for (const option of CADENCE_OPTIONS) expect(selectCadence(option.seconds)).toBe(String(option.seconds));
    expect(selectCadence(5_400)).toBe(CUSTOM_CADENCE_VALUE);
  });

  it("labels a preset and marks anything else custom", () => {
    expect(cadenceLabel("21600")).toBe("6 hours");
    expect(cadenceLabel(CUSTOM_CADENCE_VALUE)).toBe(CUSTOM_CADENCE_LABEL);
    expect(cadenceLabel("5400")).toBe(CUSTOM_CADENCE_LABEL);
  });
});

describe("shapeBudget", () => {
  it("keeps digits only and leaves an empty field empty", () => {
    expect(shapeBudget("12a3.5")).toBe("1235");
    expect(shapeBudget("")).toBe("");
  });
});

describe("validateIssueExecutionFields", () => {
  it("accepts the prefilled form", () => {
    expect(validateIssueExecutionFields(values())).toEqual({});
  });

  it("requires a whole budget of at least one while ticking", () => {
    expect(validateIssueExecutionFields(values({ budget: "" }))).toEqual({ budget: expect.any(String) });
    expect(validateIssueExecutionFields(values({ budget: "0" }))).toEqual({ budget: expect.any(String) });
    expect(validateIssueExecutionFields(values({ budget: "1" }))).toEqual({});
  });

  it("validates nothing about the policy while automated runs are off", () => {
    expect(validateIssueExecutionFields(values({ ticking: false, budget: "", noCap: false }))).toEqual({});
    expect(validateIssueExecutionFields(values({ noCap: true, budget: "" }))).toEqual({});
  });
});

describe("budgetOnSave", () => {
  it("writes the sentinel for no cap, the typed cap, or the default", () => {
    expect(budgetOnSave(values({ noCap: true }))).toBe(INFINITE_MAX_TICKS);
    expect(budgetOnSave(values({ budget: "12" }))).toBe(12);
    expect(budgetOnSave(values({ budget: "" }))).toBe(DEFAULT_MAX_TICKS);
    expect(budgetOnSave(values({ budget: "0" }))).toBe(1);
  });
});

describe("stages", () => {
  it("reads a missing key as Auto with both stages on", () => {
    expect(stagesFrom(undefined)).toEqual({ stagesMode: "auto", reviewStage: true, testStage: true });
    expect(stagesFrom({})).toEqual({ stagesMode: "auto", reviewStage: true, testStage: true });
    expect(issueExecutionFormFrom(STORED)).toMatchObject({
      stagesMode: "auto",
      reviewStage: true,
      testStage: true,
    });
  });

  it("reads each stored shape onto the form", () => {
    expect(stagesFrom({ agent_stages: { mode: "custom", review: false, test: true } })).toEqual({
      stagesMode: "custom",
      reviewStage: false,
      testStage: true,
    });
    expect(stagesFrom({ agent_stages: { mode: "custom" } })).toEqual({
      stagesMode: "custom",
      reviewStage: true,
      testStage: true,
    });
    // Auto keeps the stored toggles so they reappear under Customize.
    expect(stagesFrom({ agent_stages: { mode: "auto", review: false, test: false } })).toEqual({
      stagesMode: "auto",
      reviewStage: false,
      testStage: false,
    });
  });

  it("detects a change against the stored setting", () => {
    expect(stagesChanged(values(), STORED)).toBe(false);
    expect(stagesChanged(values({ stagesMode: "custom" }), STORED)).toBe(true);
    expect(stagesChanged(values({ testStage: false }), STORED)).toBe(true);
  });

  it("writes the whole key only when the stage setting changed", () => {
    expect(buildIssueExecutionPayload({ values: values(), cadenceDirty: false }).settings).toBeUndefined();
    expect(
      buildIssueExecutionPayload({ values: values({ stagesMode: "auto" }), cadenceDirty: false, stagesDirty: true })
        .settings
    ).toEqual({ agent_stages: { mode: "auto", review: true, test: true } });
    expect(
      buildIssueExecutionPayload({
        values: values({ stagesMode: "custom", reviewStage: false, testStage: true }),
        cadenceDirty: false,
        stagesDirty: true,
      }).settings
    ).toEqual({ agent_stages: { mode: "custom", review: false, test: true } });
    expect(
      buildIssueExecutionPayload({
        values: values({ stagesMode: "custom", reviewStage: false, testStage: false }),
        cadenceDirty: false,
        stagesDirty: true,
      }).settings
    ).toEqual({ agent_stages: { mode: "custom", review: false, test: false } });
  });
});

describe("buildIssueExecutionPayload", () => {
  it("carries only the execution fields, never General ones", () => {
    const payload = buildIssueExecutionPayload({ values: values(), cadenceDirty: false });
    expect(payload).toEqual({
      agent_ticking_enabled: true,
      agent_default_max_ticks: 7,
    });
    expect("name" in payload).toBe(false);
    expect("identifier" in payload).toBe(false);
    expect("logo_props" in payload).toBe(false);
    // Runner is the only executor: the tab never writes one.
    expect("default_agent_executor" in payload).toBe(false);
  });

  it("leaves per-stage cadence out unless the picker moved", () => {
    const clean = buildIssueExecutionPayload({ values: values(), cadenceDirty: false });
    expect(clean.agent_default_interval_seconds).toBeUndefined();
    expect(clean.agent_review_default_interval_seconds).toBeUndefined();
    expect(clean.agent_test_default_interval_seconds).toBeUndefined();
  });

  it("writes a picked cadence to every ticking stage", () => {
    const payload = buildIssueExecutionPayload({ values: values({ cadence: "1800" }), cadenceDirty: true });
    expect(payload.agent_default_interval_seconds).toBe(1_800);
    expect(payload.agent_review_default_interval_seconds).toBe(1_800);
    expect(payload.agent_test_default_interval_seconds).toBe(1_800);
  });

  it("writes no stage columns for the custom marker, and reads presets as seconds", () => {
    const payload = buildIssueExecutionPayload({
      values: values({ cadence: CUSTOM_CADENCE_VALUE }),
      cadenceDirty: true,
    });
    expect("agent_default_interval_seconds" in payload).toBe(false);
    expect("agent_review_default_interval_seconds" in payload).toBe(false);
    expect("agent_test_default_interval_seconds" in payload).toBe(false);
    expect(cadenceSeconds("21600")).toBe(21_600);
    expect(cadenceSeconds(CUSTOM_CADENCE_VALUE)).toBeNull();
    expect(cadenceSeconds("not-a-number")).toBeNull();
    expect(cadenceSeconds("0")).toBeNull();
  });

  it("writes the no-cap sentinel and the switched-off ticking flag", () => {
    const payload = buildIssueExecutionPayload({
      values: values({ noCap: true, budget: "", ticking: false }),
      cadenceDirty: false,
    });
    expect(payload.agent_default_max_ticks).toBe(INFINITE_MAX_TICKS);
    expect(payload.agent_ticking_enabled).toBe(false);
  });
});

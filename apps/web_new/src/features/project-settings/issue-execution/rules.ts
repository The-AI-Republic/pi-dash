// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Pure rules for the project-settings Issue Execution tab
// (parity/specs/project-settings-general.md §PSET-009). Render-free so
// the form, the write payload and the unit suites share one answer: the
// automated-run policy math, the budget shaper and the stage-setting
// shapes. There is no executor choice: projects run on runners and the
// default pod decides who runs the work (Pi Dash Agent design §6), so the
// tab neither shows nor writes `default_agent_executor`.

import { type ProjectSettingsDetail, type ProjectUpdateInput } from "@open-dash/api-client";

/** Field-level messages the form renders inline. */
export const BUDGET_REQUIRED_MESSAGE = "Enter a run budget, or tick no cap";
export const BUDGET_BELOW_ONE_MESSAGE = "The run budget must be at least one";

/** Default run pool when the stored budget is uncapped and none was typed. */
export const DEFAULT_MAX_TICKS = 10;
/** The server's no-cap sentinel for the run pool. */
export const INFINITE_MAX_TICKS = -1;

/** Cadence presets from half an hour through a day (PSET-009). */
export const CADENCE_OPTIONS = [
  { seconds: 1_800, label: "30 minutes" },
  { seconds: 3_600, label: "1 hour" },
  { seconds: 10_800, label: "3 hours" },
  { seconds: 21_600, label: "6 hours" },
  { seconds: 43_200, label: "12 hours" },
  { seconds: 86_400, label: "24 hours" },
] as const;

/** Marker the picker shows for a rhythm outside the presets. */
export const CUSTOM_CADENCE_VALUE = "custom";
export const CUSTOM_CADENCE_LABEL = "Custom";

/** Shape the tab renders; every editable field is a string. */
export interface IssueExecutionFormValues {
  ticking: boolean;
  budget: string;
  noCap: boolean;
  /** True while the budget field is blank or uncapped; kept for restore. */
  lastCappedBudget: string;
  cadence: string;
  /** Which stages run an agent: the agent decides, or the toggles below. */
  stagesMode: StagesMode;
  /** In Review runs an agent (read under Customize; kept under Auto). */
  reviewStage: boolean;
  /** In Test runs an agent (read under Customize; kept under Auto). */
  testStage: boolean;
}

/** The stage-setting modes (`settings.agent_stages.mode`). */
export type StagesMode = "auto" | "custom";

/** The two choices of the Stages select. */
export const STAGES_MODE_OPTIONS: ReadonlyArray<{ id: StagesMode; label: string }> = [
  { id: "auto", label: "Auto — the agent decides which stages a work item needs" },
  { id: "custom", label: "Customize" },
];

/** Helper text under the Stages control. */
export const STAGES_HELP =
  "A stage that is off is only a label. Work items can still be moved there, but no agent run starts unless you start one.";

/** The stage values the form reads from a stored `settings.agent_stages`; missing reads as Auto, both on. */
export function stagesFrom(
  settings: ProjectSettingsDetail["settings"]
): Pick<IssueExecutionFormValues, "stagesMode" | "reviewStage" | "testStage"> {
  const stored = settings?.agent_stages;
  return {
    stagesMode: stored?.mode === "custom" ? "custom" : "auto",
    reviewStage: stored?.review ?? true,
    testStage: stored?.test ?? true,
  };
}

/** Whether the form's stage values differ from the stored ones. */
export function stagesChanged(
  values: IssueExecutionFormValues,
  project: Pick<ProjectSettingsDetail, "settings">
): boolean {
  const stored = stagesFrom(project.settings);
  return (
    values.stagesMode !== stored.stagesMode ||
    values.reviewStage !== stored.reviewStage ||
    values.testStage !== stored.testStage
  );
}

export type IssueExecutionField = "budget";
export type IssueExecutionFieldErrors = Partial<Record<IssueExecutionField, string>>;

/** The stored budget when it is a real cap, else null (uncapped/unset). */
export function cappedBudgetOf(project: Pick<ProjectSettingsDetail, "agent_default_max_ticks">): number | null {
  return project.agent_default_max_ticks > 0 ? project.agent_default_max_ticks : null;
}

/** Prefill the form from the stored row. */
export function issueExecutionFormFrom(project: ProjectSettingsDetail): IssueExecutionFormValues {
  const capped = cappedBudgetOf(project);
  return {
    ticking: project.agent_ticking_enabled,
    budget: capped === null ? "" : String(capped),
    noCap: capped === null,
    lastCappedBudget: String(capped ?? DEFAULT_MAX_TICKS),
    cadence: selectCadence(project.agent_default_interval_seconds),
    ...stagesFrom(project.settings),
  };
}

/**
 * Re-seat the form on a freshly saved row while keeping the cap the
 * operator typed. A no-cap save stores the `-1` sentinel, so the row alone
 * cannot say what the budget was before the tick; the typed value is the
 * only memory of it and unticking must restore it (PSET-009).
 */
export function reseatIssueExecutionForm(
  saved: ProjectSettingsDetail,
  previous: Pick<IssueExecutionFormValues, "lastCappedBudget">
): IssueExecutionFormValues {
  const next = issueExecutionFormFrom(saved);
  if (!next.noCap) return next;
  const typed = previous.lastCappedBudget.trim();
  return typed === "" || Number(typed) < 1 ? next : { ...next, lastCappedBudget: typed };
}

/** Which cadence option a stored rhythm is; an out-of-band value is custom. */
export function selectCadence(seconds: number): string {
  if (CADENCE_OPTIONS.some((option) => option.seconds === seconds)) return String(seconds);
  return CUSTOM_CADENCE_VALUE;
}

/** Visible label for the current cadence choice. */
export function cadenceLabel(choice: string): string {
  const preset = CADENCE_OPTIONS.find((option) => String(option.seconds) === choice);
  return preset?.label ?? CUSTOM_CADENCE_LABEL;
}

/** Whole, non-negative budget characters only; empty stays empty. */
export function shapeBudget(value: string): string {
  return value.replace(/[^\d]/g, "");
}

/**
 * Client-side field rules.
 */
export function validateIssueExecutionFields(values: IssueExecutionFormValues): IssueExecutionFieldErrors {
  const errors: IssueExecutionFieldErrors = {};
  // Nothing validates while the clock is off (PSET-009).
  if (values.ticking && !values.noCap) {
    if (values.budget.trim() === "") errors.budget = BUDGET_REQUIRED_MESSAGE;
    else if (Number(values.budget) < 1) errors.budget = BUDGET_BELOW_ONE_MESSAGE;
  }
  return errors;
}

/** The budget value a save writes: the no-cap sentinel, the typed cap, or the default. */
export function budgetOnSave(values: IssueExecutionFormValues): number {
  if (values.noCap) return INFINITE_MAX_TICKS;
  const trimmed = values.budget.trim();
  if (trimmed === "") return DEFAULT_MAX_TICKS;
  return Math.max(1, Number(trimmed));
}

export interface BuildIssueExecutionPayloadInput {
  values: IssueExecutionFormValues;
  /** True when the cadence picker moved in this form session. */
  cadenceDirty: boolean;
  /**
   * True when the stage setting differs from the stored one. The key is
   * written only then, so an unrelated save never touches it.
   */
  stagesDirty?: boolean;
}

/**
 * The project PATCH body (PSET-009). Per-stage cadence columns ride along
 * only when the picker moved, so a rhythm set elsewhere survives an
 * unrelated save.
 */
export function buildIssueExecutionPayload({
  values,
  cadenceDirty,
  stagesDirty = false,
}: BuildIssueExecutionPayloadInput): ProjectUpdateInput {
  const payload: ProjectUpdateInput = {
    agent_ticking_enabled: values.ticking,
    agent_default_max_ticks: budgetOnSave(values),
  };
  // The custom marker is a caption, never a rhythm: a save writes the
  // stage columns only for a real preset.
  const seconds = cadenceSeconds(values.cadence);
  if (cadenceDirty && seconds !== null) {
    payload.agent_default_interval_seconds = seconds;
    payload.agent_review_default_interval_seconds = seconds;
    payload.agent_test_default_interval_seconds = seconds;
  }
  if (stagesDirty) {
    payload.settings = {
      agent_stages: { mode: values.stagesMode, review: values.reviewStage, test: values.testStage },
    };
  }
  return payload;
}

/** A cadence choice as whole seconds, or null for the custom marker. */
export function cadenceSeconds(choice: string): number | null {
  if (choice === CUSTOM_CADENCE_VALUE) return null;
  const seconds = Number(choice);
  return Number.isFinite(seconds) && seconds > 0 ? seconds : null;
}

/** What the Execution section says in place of the old executor picker. */
export const EXECUTION_TARGET_NOTE =
  "Work in this project runs on runners. The project's default pod decides who runs new work; pick a pod or a specific runner on each work item to change it.";

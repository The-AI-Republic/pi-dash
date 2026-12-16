// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Execution section (PSET-009): the cadence choice list, the runs-on note
// that replaced the executor picker, the inert policy while ticking is off,
// and the budget/no-cap edits the form receives.
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { describe, expect, it, vi } from "vitest";

import {
  CADENCE_OPTIONS,
  CUSTOM_CADENCE_VALUE,
  issueExecutionFormFrom,
  type IssueExecutionFormValues,
} from "../rules.js";
import type { ProjectSettingsDetail } from "@open-dash/api-client";
import { cadenceChoices, ExecutionSection } from "./ExecutionSection.js";

function stored(overrides: Partial<ProjectSettingsDetail> = {}): ProjectSettingsDetail {
  return {
    name: "Website relaunch",
    identifier: "WEB",
    description: "",
    network: 0,
    timezone: "UTC",
    base_branch: "main",
    repo_url: "",
    logo_props: {},
    default_agent_executor: "local_runner",
    agent_ticking_enabled: true,
    agent_default_max_ticks: 6,
    agent_default_interval_seconds: 10_800,
    agent_review_default_interval_seconds: 10_800,
    agent_test_default_interval_seconds: 10_800,
    ...overrides,
  } as ProjectSettingsDetail;
}

function setup(
  overrides: Partial<Parameters<typeof ExecutionSection>[0]> & { form?: Partial<IssueExecutionFormValues> } = {}
) {
  const { form, ...rest } = overrides;
  const onChange = vi.fn();
  render(
    <ExecutionSection
      values={{ ...issueExecutionFormFrom(stored()), ...form }}
      errors={{}}
      disabled={false}
      onChange={onChange}
      {...rest}
    />
  );
  return { onChange };
}

describe("cadenceChoices", () => {
  it("lists the presets and never offers the custom marker as a pick", () => {
    expect(cadenceChoices()).toEqual(
      CADENCE_OPTIONS.map((option) => ({ id: String(option.seconds), label: option.label }))
    );
    expect(cadenceChoices().some((option) => option.id === CUSTOM_CADENCE_VALUE)).toBe(false);
  });
});

describe("ExecutionSection", () => {
  it("explains that work runs on runners instead of offering an executor choice", () => {
    setup();
    expect(screen.getByTestId("general-execution-target-note")).toHaveTextContent("default pod");
    expect(screen.queryByTestId("general-executor-trigger")).not.toBeInTheDocument();
    expect(screen.queryByText(/cloud agent|desktop agent/i)).not.toBeInTheDocument();
  });

  it("leaves the budget and cadence inert while ticking is off without disabling the switch", () => {
    setup({ form: { ticking: false } });
    expect(screen.getByRole("spinbutton", { name: "Run budget per work item" })).toBeDisabled();
    expect(screen.getByTestId("general-cadence-trigger")).toBeDisabled();
    expect(screen.getByTestId("general-ticking")).toHaveAttribute("aria-checked", "false");
    expect(screen.getByTestId("general-ticking")).not.toHaveAttribute("aria-disabled", "true");
  });

  it("passes a typed budget with the remembered cap and no-cap off", () => {
    const { onChange } = setup();
    const budget = screen.getByRole("spinbutton", { name: "Run budget per work item" });
    fireEvent.change(budget, { target: { value: "12" } });
    expect(onChange).toHaveBeenLastCalledWith({ budget: "12", lastCappedBudget: "12", noCap: false });
  });

  it("keeps the last cap when the budget is cleared", () => {
    const { onChange } = setup();
    fireEvent.change(screen.getByRole("spinbutton", { name: "Run budget per work item" }), { target: { value: "" } });
    expect(onChange).toHaveBeenLastCalledWith({ budget: "", lastCappedBudget: "6", noCap: false });
  });

  it("remembers the cap across the no-cap toggle", async () => {
    const user = userEvent.setup();
    const { onChange } = setup();
    await user.click(screen.getByTestId("general-nocap"));
    expect(onChange).toHaveBeenCalledWith({ noCap: true, budget: "" });
  });

  it("reports the switch and a picked cadence", async () => {
    const user = userEvent.setup();
    const { onChange } = setup();
    await user.click(screen.getByTestId("general-ticking"));
    expect(onChange).toHaveBeenCalledWith({ ticking: false });
    await user.click(screen.getByTestId("general-cadence-trigger"));
    await user.click(screen.getByRole("option", { name: "30 minutes" }));
    expect(onChange).toHaveBeenCalledWith({ cadence: "1800" });
  });

  it("marks an out-of-band rhythm as custom without offering it as a choice", async () => {
    const user = userEvent.setup();
    const { onChange } = setup({ form: { cadence: CUSTOM_CADENCE_VALUE } });
    expect(screen.getByTestId("general-cadence")).toHaveTextContent("Custom");
    await user.click(screen.getByTestId("general-cadence-trigger"));
    expect(screen.queryByRole("option", { name: "Custom" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("option", { name: "6 hours" }));
    expect(onChange).toHaveBeenCalledWith({ cadence: "21600" });
  });

  it("renders an inline budget error", () => {
    setup({ errors: { budget: "The run budget must be at least one" } });
    expect(screen.getByText("The run budget must be at least one")).toBeInTheDocument();
  });

  it("defaults to Auto with no stage toggles and the helper text", () => {
    setup();
    expect(screen.getByTestId("general-stages-mode")).toHaveTextContent("Auto");
    expect(screen.queryByTestId("general-stages-toggle-trigger")).not.toBeInTheDocument();
    expect(screen.getByTestId("general-stages")).toHaveTextContent("A stage that is off is only a label.");
  });

  it("reports a picked mode", async () => {
    const user = userEvent.setup();
    const { onChange } = setup();
    await user.click(screen.getByTestId("general-stages-mode-trigger"));
    await user.click(screen.getByRole("option", { name: "Customize" }));
    expect(onChange).toHaveBeenCalledWith({ stagesMode: "custom" });
  });

  it("toggles In Review and In Test under Customize, never In Progress", () => {
    const { onChange } = setup({ form: { stagesMode: "custom", reviewStage: true, testStage: false } });
    expect(screen.getByTestId("general-stages-enabled")).toHaveTextContent("In Progress, In Review");
    // fireEvent drives the real click path (see the kit Menu suite).
    fireEvent.click(screen.getByTestId("general-stages-toggle-trigger"));
    const progress = screen.getByRole("menuitem", { name: /In Progress/ });
    expect(progress).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(screen.getByRole("menuitem", { name: /In Review/ }));
    expect(onChange).toHaveBeenCalledWith({ reviewStage: false });
    fireEvent.click(screen.getByRole("menuitem", { name: /In Test/ }));
    expect(onChange).toHaveBeenCalledWith({ testStage: true });
    expect(onChange).not.toHaveBeenCalledWith(expect.objectContaining({ stagesMode: expect.anything() }));
  });

  it("keeps the Stages block usable while automated runs are off", () => {
    // A person moving a work item into a stage still starts one run then.
    setup({ form: { ticking: false, stagesMode: "custom" } });
    expect(screen.getByTestId("general-stages-mode-trigger")).not.toBeDisabled();
    expect(screen.getByTestId("general-stages-toggle-trigger")).not.toBeDisabled();
  });

  it("disables the Stages block for someone who cannot edit", () => {
    setup({ disabled: true, form: { stagesMode: "custom" } });
    expect(screen.getByTestId("general-stages-mode-trigger")).toBeDisabled();
    expect(screen.getByTestId("general-stages-toggle-trigger")).toBeDisabled();
  });
});

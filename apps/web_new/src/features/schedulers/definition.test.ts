// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import {
  DEFAULT_SCHEDULER_COLOR,
  deriveSchedulerHandle,
  emptySchedulerDefinition,
  hasSchedulerDefinitionErrors,
  isSchedulerSwatchColor,
  NAME_NEEDS_ALNUM_MESSAGE,
  SCHEDULER_COLOR_SWATCHES,
  validateSchedulerDefinition,
} from "./definition.js";
import slugVectors from "../../../../../rust-api/fixtures/app_scheduler/serializers/slug_vectors.json";

describe("scheduler definition rules", () => {
  it("creates the enabled blank definition", () => {
    expect(emptySchedulerDefinition()).toEqual({
      name: "",
      description: "",
      prompt: "",
      color: DEFAULT_SCHEDULER_COLOR,
      isEnabled: true,
    });
  });

  it.each([
    ["Weekly Report", "weekly-report"],
    ["  Build & Review!  ", "build-review"],
    ["Already---Dashed", "already-dashed"],
    ["!!!", ""],
  ])("derives %j as %j", (name, expected) => {
    expect(deriveSchedulerHandle(name)).toBe(expected);
  });

  it("matches the shared slug vectors the server checks", () => {
    // The Rust suite reads the same file
    // (rust-api/fixtures/app_scheduler/serializers/slug_vectors.json), so a
    // drift in the derivation rule fails here and there together.
    expect(Array.isArray(slugVectors)).toBe(true);
    expect(slugVectors.length).toBeGreaterThan(0);
    for (const { name, slug } of slugVectors) {
      expect(deriveSchedulerHandle(name), `name ${JSON.stringify(name)}`).toBe(slug);
    }
  });

  it("caps the derived handle at 64 characters", () => {
    expect(deriveSchedulerHandle("A".repeat(70))).toBe("A".repeat(64).toLowerCase());
    expect(deriveSchedulerHandle(`${"a".repeat(63)} b`)).toBe("a".repeat(63));
  });

  it("accepts a complete valid definition", () => {
    const errors = validateSchedulerDefinition({
      name: "Weekly report",
      description: "Summary",
      prompt: "Review the week",
      color: "#A1b2C3",
      isEnabled: false,
    });
    expect(errors).toEqual({});
    expect(hasSchedulerDefinitionErrors(errors)).toBe(false);
  });

  it("reports every required or malformed field", () => {
    const errors = validateSchedulerDefinition({
      name: "  ",
      description: "",
      prompt: " ",
      color: "red",
      isEnabled: true,
    });
    expect(errors).toEqual({
      name: "Enter a scheduler name.",
      prompt: "Enter the base prompt.",
      color: "Choose a six-digit hex color.",
    });
    expect(hasSchedulerDefinitionErrors(errors)).toBe(true);
  });

  it("blocks a name with no letter or digit before any request", () => {
    for (const name of ["!!!", "日本語", "   ---   "]) {
      expect(validateSchedulerDefinition({ ...emptySchedulerDefinition(), name, prompt: "Prompt" })).toEqual({
        name: NAME_NEEDS_ALNUM_MESSAGE,
      });
    }
  });

  it("defaults to the first of sixteen preset swatches", () => {
    expect(SCHEDULER_COLOR_SWATCHES).toHaveLength(16);
    expect(DEFAULT_SCHEDULER_COLOR).toBe(SCHEDULER_COLOR_SWATCHES[0]);
    expect(DEFAULT_SCHEDULER_COLOR).toBe("#3b82f6");
  });

  it("recognizes swatch colors case-insensitively", () => {
    expect(isSchedulerSwatchColor("#3b82f6")).toBe(true);
    expect(isSchedulerSwatchColor("#F59E0B")).toBe(true);
    expect(isSchedulerSwatchColor("#112233")).toBe(false);
    expect(isSchedulerSwatchColor("")).toBe(false);
  });
});

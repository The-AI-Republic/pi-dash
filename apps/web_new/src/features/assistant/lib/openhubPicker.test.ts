// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// OpenHub composer picker state (NEWPIDASH-303): the visibility gate
// (OpenHub lane with access and a selected OpenHub row only) and the
// option labels (credit badge plus the default mark that points a
// credit-blocked turn back at the free model).
import { describe, expect, it } from "vitest";

import type { AssistantConnectionList, LlmConfig } from "@open-dash/api-client";

import type { ModelChoice } from "../../cloud-assistant/index.js";
import {
  OPENHUB_DEFAULT_MODEL,
  OPENHUB_DEFAULT_SUFFIX,
  pickerOptionLabel,
  selectedOpenHubConnection,
  shouldShowOpenHubPicker,
} from "./openhubPicker.js";

const ROW = {
  id: "123e4567-e89b-12d3-a456-426614174001",
  kind: "openhub" as const,
  provider_kind: "openhub",
  base_url: "",
  model_name: "moonshotai/kimi-k3",
  has_api_key: true,
  is_selected: true,
  last_verified_at: null,
  created_at: null,
  connected: true,
  uses_chatgpt_plan: false,
};

const LIST: AssistantConnectionList = {
  connections: [ROW],
  codex_model_options: [],
  has_codex_credential: false,
  openai_login_available: false,
  openhub_model_options: ["moonshotai/kimi-k3", "openhub_free_llm"],
  openhub_wallet_url: "",
};

const OPENHUB: LlmConfig = {
  provider_kind: "openhub",
  base_url: "",
  model_name: "moonshotai/kimi-k3",
  has_api_key: true,
  last_verified_at: null,
  credential_mode: "openhub",
  has_openhub_access: true,
};

describe("selectedOpenHubConnection", () => {
  it("returns the selected OpenHub row for an OpenHub lane with access", () => {
    expect(selectedOpenHubConnection(OPENHUB, LIST)).toEqual(ROW);
  });

  it("hides the picker for a self-supplied lane", () => {
    expect(selectedOpenHubConnection({ ...OPENHUB, credential_mode: "byok", has_byok_api_key: true }, LIST)).toBeNull();
  });

  it("hides the picker for a Codex lane", () => {
    expect(selectedOpenHubConnection({ ...OPENHUB, credential_mode: "codex", has_codex_token: true }, LIST)).toBeNull();
  });

  it("hides the picker without OpenHub access", () => {
    expect(selectedOpenHubConnection({ ...OPENHUB, has_openhub_access: false }, LIST)).toBeNull();
    expect(selectedOpenHubConnection({ ...OPENHUB, has_openhub_access: undefined }, LIST)).toBeNull();
  });

  it("hides the picker when no OpenHub row is selected", () => {
    const unselected = { ...LIST, connections: [{ ...ROW, is_selected: false }] };
    expect(selectedOpenHubConnection(OPENHUB, unselected)).toBeNull();
  });

  it("hides the picker while the config or the list is unloaded", () => {
    expect(selectedOpenHubConnection(undefined, LIST)).toBeNull();
    expect(selectedOpenHubConnection(null, LIST)).toBeNull();
    expect(selectedOpenHubConnection(OPENHUB, undefined)).toBeNull();
  });
});

describe("shouldShowOpenHubPicker", () => {
  it("mirrors the gate", () => {
    expect(shouldShowOpenHubPicker(OPENHUB, LIST)).toBe(true);
    expect(shouldShowOpenHubPicker({ ...OPENHUB, credential_mode: "byok" }, LIST)).toBe(false);
  });
});

describe("pickerOptionLabel", () => {
  const choice = (overrides: Partial<ModelChoice>): ModelChoice => ({
    value: "moonshotai/kimi-k3",
    label: "Balanced hosted model",
    credit: null,
    badge: null,
    selectable: true,
    ...overrides,
  });

  it("marks the default model", () => {
    expect(OPENHUB_DEFAULT_MODEL).toBe("openhub_free_llm");
    expect(pickerOptionLabel(choice({ value: OPENHUB_DEFAULT_MODEL }), true)).toBe(
      `Balanced hosted model${OPENHUB_DEFAULT_SUFFIX}`
    );
  });

  it("stamps the credit badge and the default mark together", () => {
    expect(pickerOptionLabel(choice({ badge: "Free" }), true)).toBe(
      `Balanced hosted model (Free)${OPENHUB_DEFAULT_SUFFIX}`
    );
  });

  it("leaves a non-default model unmarked", () => {
    expect(pickerOptionLabel(choice({}), false)).toBe("Balanced hosted model");
  });
});

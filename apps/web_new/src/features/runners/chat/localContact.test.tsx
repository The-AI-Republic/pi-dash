// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Built-in contact availability (NEWFRONT-553, RUN-033): the contact is
// absent without the local platform capability, linked when the server
// reports the agent available, and shown with the server's reason when it
// refuses. A failed check reads as unavailable in its own words.
import { QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const contracts = vi.hoisted(() => ({ getOpenDashAgentProfile: vi.fn() }));
const platformState = vi.hoisted(() => ({ localChat: true }));

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@open-dash/api-client")>();
  return { ...original, ...contracts };
});
vi.mock("../../../core/platform/index.js", () => ({
  get platform() {
    return {
      kind: "desktop",
      get localChat() {
        return platformState.localChat ? {} : undefined;
      },
    };
  },
}));
vi.mock("../../../core/platform/local-chat.js", () => ({
  hasLocalChat: () => platformState.localChat,
}));

const { createAppClient, resetAppClient } = await import("../../../core/api/client.js");
const { testClient } = await import("./harness.js");
const { PIDASH_AGENT_NAME } = await import("../../../shared/lib/runnerIdentity.js");
const { LOCAL_CONTACT_LABEL, hasLocalChat, openDashAgentContactAvailability, useOpenDashAgentContact } =
  await import("./localContact.js");

const Provider = QueryClientProvider as unknown as React.ComponentType<{
  client: ReturnType<typeof testClient>;
  children?: React.ReactNode;
}>;

function setup() {
  const client = testClient();
  const wrapper = ({ children }: { children: React.ReactNode }) => <Provider client={client}>{children}</Provider>;
  return renderHook(() => useOpenDashAgentContact(), { wrapper });
}

function profile(available: boolean, reason_code = ""): { available: boolean; reason_code: string } {
  return { available, reason_code };
}

beforeEach(() => {
  createAppClient("https://api.test", {} as never);
  contracts.getOpenDashAgentProfile.mockResolvedValue(profile(true));
  platformState.localChat = false;
});

afterEach(() => {
  contracts.getOpenDashAgentProfile.mockReset();
  resetAppClient();
});

describe("openDashAgentContactAvailability", () => {
  it("translates an available answer and a refusal", () => {
    expect(openDashAgentContactAvailability(profile(true))).toEqual({ unavailableReason: null });
    expect(openDashAgentContactAvailability(profile(false, "managed_runner_disabled"))).toEqual({
      unavailableReason: "The Open Dash Agent is switched off on this server.",
    });
    expect(openDashAgentContactAvailability(profile(false, "odd_code"))).toEqual({ unavailableReason: "odd_code" });
  });
});

describe("hasLocalChat", () => {
  it("follows the platform's capability", () => {
    expect(hasLocalChat()).toBe(false);
    platformState.localChat = true;
    expect(hasLocalChat()).toBe(true);
  });
});

describe("useOpenDashAgentContact", () => {
  it("offers no contact and reads nothing without the capability", () => {
    const { result } = setup();
    expect(result.current).toEqual([]);
    expect(contracts.getOpenDashAgentProfile).not.toHaveBeenCalled();
  });

  it("offers a linked contact when the agent is available", async () => {
    platformState.localChat = true;
    contracts.getOpenDashAgentProfile.mockResolvedValue(profile(true));
    const { result } = setup();
    await waitFor(() => expect(result.current[0]?.unavailableReason).toBeNull());
    expect(result.current).toEqual([
      { id: "opendash-builtin", name: PIDASH_AGENT_NAME, label: LOCAL_CONTACT_LABEL, unavailableReason: null },
    ]);
  });

  it("offers the contact disabled with the server's reason while the check is out", async () => {
    platformState.localChat = true;
    let answer: (value: { available: boolean; reason_code: string }) => void = () => undefined;
    contracts.getOpenDashAgentProfile.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    const { result } = setup();
    // Before the answer lands there is no reason: the entry reads as available
    // until the server says otherwise.
    expect(result.current[0]?.unavailableReason).toBeNull();
    answer(profile(false, "llm_config_missing"));
    await waitFor(() =>
      expect(result.current[0]?.unavailableReason).toBe(
        "No model is configured for AI runs yet. Set one up in the AI settings."
      )
    );
  });

  it("reads a failed check as unavailable in the failure's own words", async () => {
    platformState.localChat = true;
    contracts.getOpenDashAgentProfile.mockRejectedValue(new Error("Desktop session required"));
    const { result } = setup();
    await waitFor(() => expect(result.current[0]?.unavailableReason).toBe("Desktop session required"));
  });

  it("reads an unreadable failure as a plain unavailability", async () => {
    platformState.localChat = true;
    contracts.getOpenDashAgentProfile.mockRejectedValue({ code: 500 });
    const { result } = setup();
    await waitFor(() => expect(result.current[0]?.unavailableReason).toBe("Open Dash Agent is unavailable."));
  });
});

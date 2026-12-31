// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import type { DaemonPidashAgentStatus } from "../../../core/platform/index.js";
import {
  THIS_COMPUTER_RECONNECT_LABEL,
  THIS_COMPUTER_TURN_ON_LABEL,
  thisComputerActionLabel,
  thisComputerStatus,
} from "./thisComputer.js";

function detail(overrides: Partial<DaemonPidashAgentStatus> = {}): DaemonPidashAgentStatus {
  return { state: "available", sign_in_state: "active", ...overrides };
}

describe("thisComputerStatus", () => {
  it("reads on for a live signed-in engine", () => {
    expect(thisComputerStatus(detail())).toEqual({ label: "Pi Dash Agent on", tone: "success", action: null });
    expect(thisComputerStatus(detail({ sign_in_state: "expiring" }))).toMatchObject({ action: null });
    expect(thisComputerStatus(detail({ sign_in_state: "expired" }))).toMatchObject({ action: null });
  });

  it("reads the owner's pause with no fix-it button", () => {
    expect(thisComputerStatus(detail({ paused_by_owner: true, sign_in_state: "signed_out" }))).toEqual({
      label: "Pi Dash Agent paused by you",
      tone: "warning",
      action: null,
    });
  });

  it("reads the server's automatic pause with its reason", () => {
    expect(
      thisComputerStatus(detail({ auto_pause_reason: "wallet_empty", pause_checked_at: "2026-01-01T00:00:00Z" }))
    ).toEqual({ label: "Pi Dash Agent paused: wallet is empty", tone: "warning", action: null });
    expect(thisComputerStatus(detail({ auto_pause_reason: "future-reason" }))).toEqual({
      label: "Pi Dash Agent paused: future-reason",
      tone: "warning",
      action: null,
    });
  });

  it("reads never turned on with the turn-on fix", () => {
    expect(thisComputerStatus(detail({ sign_in_state: "never" }))).toEqual({
      label: "Pi Dash Agent never turned on",
      tone: "neutral",
      action: "turn_on",
    });
  });

  it("reads signed out with the reconnect fix", () => {
    expect(thisComputerStatus(detail({ sign_in_state: "signed_out" }))).toEqual({
      label: "Pi Dash Agent signed out",
      tone: "neutral",
      action: "reconnect",
    });
  });

  it("reads revoked with the reconnect fix", () => {
    expect(thisComputerStatus(detail({ sign_in_state: "revoked" }))).toEqual({
      label: "Pi Dash Agent sign-in revoked",
      tone: "neutral",
      action: "reconnect",
    });
  });

  it("reads an unavailable engine with its reason and no button", () => {
    expect(thisComputerStatus(detail({ state: "unavailable", reason_code: "engine_not_installed" }))).toEqual({
      label: "Pi Dash Agent unavailable: engine_not_installed",
      tone: "neutral",
      action: null,
    });
    expect(thisComputerStatus(detail({ state: "unavailable" }))).toEqual({
      label: "Pi Dash Agent unavailable",
      tone: "neutral",
      action: null,
    });
  });

  it("reads nothing when the daemon reported no engine detail", () => {
    expect(thisComputerStatus(null)).toBeNull();
    expect(thisComputerStatus(undefined)).toBeNull();
  });
});

describe("thisComputerActionLabel", () => {
  it("names both versions of the fix-it button", () => {
    expect(thisComputerActionLabel("turn_on")).toBe(THIS_COMPUTER_TURN_ON_LABEL);
    expect(thisComputerActionLabel("turn_on")).toBe("Turn on the Pi Dash Agent");
    expect(thisComputerActionLabel("reconnect")).toBe(THIS_COMPUTER_RECONNECT_LABEL);
    expect(thisComputerActionLabel("reconnect")).toBe("Reconnect the Pi Dash Agent");
  });
});

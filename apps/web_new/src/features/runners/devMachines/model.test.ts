// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { DevMachine, Runner } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  DEV_MACHINE_STATUS_LABELS,
  MACHINE_ACTION_COPY,
  devMachineName,
  devMachineStatus,
  devMachineSubline,
  isMergedMachine,
  pidashAgentState,
  machineActions,
  machineIsLive,
  machineSettings,
  machineTime,
  mergedIntoText,
  replacementCandidate,
  runnersByMachine,
  runnerCountLabel,
  shortMachineId,
  visibleDevMachines,
  type DevMachineStatus,
} from "./model.js";

function machine(overrides: Partial<DevMachine> = {}): DevMachine {
  return {
    id: "12345678-aaaa-bbbb-cccc-dddddddddddd",
    host_label: "host-a",
    label: "build box",
    visibility: 0,
    runner_count: 0,
    online_runner_count: 0,
    control_online: false,
    last_seen_at: null,
    last_heartbeat_at: null,
    revoked_at: null,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

describe("devMachineStatus", () => {
  const cases: [Partial<DevMachine>, DevMachineStatus][] = [
    [{ revoked_at: "2026-01-01T00:00:00Z", online_runner_count: 5, runner_count: 5 }, "revoked"],
    [{ online_runner_count: 1 }, "active"],
    [{ runner_count: 1 }, "offline"],
    [{}, "registered"],
  ];
  it.each(cases)("derives %o", (overrides, expected) => {
    expect(devMachineStatus(machine(overrides))).toBe(expected);
    expect(DEV_MACHINE_STATUS_LABELS[expected]).toBeTruthy();
  });
});

describe("machine naming", () => {
  it("uses the label, then the host, then the short id", () => {
    expect(devMachineName(machine())).toBe("build box");
    expect(devMachineName(machine({ label: "" }))).toBe("host-a");
    expect(devMachineName(machine({ label: "", host_label: "" }))).toBe("12345678");
    expect(shortMachineId("abcdefghij")).toBe("abcdefgh");
  });

  it("renders the host as subline only when it differs from the name", () => {
    expect(devMachineSubline(machine())).toBe("host-a");
    expect(devMachineSubline(machine({ host_label: "build box" }))).toBe("id 12345678");
    expect(devMachineSubline(machine({ label: "" }))).toBe("id 12345678");
  });
});

describe("runnerCountLabel", () => {
  it("renders the counts sentence", () => {
    expect(runnerCountLabel(machine({ online_runner_count: 2, runner_count: 3 }))).toBe("2 active / 3 total");
  });
});

describe("machineTime", () => {
  it("returns Never for a missing stamp", () => {
    expect(machineTime(null)).toBe("Never");
  });

  it("formats a present stamp with the injected formatter", () => {
    expect(machineTime("2026-01-01T00:00:00Z", () => "stamp")).toBe("stamp");
  });

  it("falls back to the locale formatter", () => {
    expect(machineTime("2026-01-01T00:00:00Z")).toBe(new Date("2026-01-01T00:00:00Z").toLocaleString());
  });
});

describe("machineActions", () => {
  it("offers all three before revocation and only delete after", () => {
    expect(machineActions(machine())).toEqual(["rotate", "revoke", "delete"]);
    expect(machineActions(machine({ revoked_at: "2026-01-01T00:00:00Z" }))).toEqual(["delete"]);
  });

  it("carries confirmation copy for every action", () => {
    for (const action of ["rotate", "revoke", "delete"] as const) {
      expect(MACHINE_ACTION_COPY[action].title).toContain("?");
      expect(MACHINE_ACTION_COPY[action].body.length).toBeGreaterThan(0);
    }
  });
});

describe("pidashAgentState", () => {
  const fmt = () => "Nov 7";
  const engine = { hasPidashAgent: true };
  const online = { control_online: true };
  it("shows nothing for a machine with no engine runner or a revoked machine", () => {
    expect(
      pidashAgentState(machine({ ...online, engine_paused_by_owner: false }), { hasPidashAgent: false })
    ).toBeNull();
    expect(
      pidashAgentState(machine({ engine_paused_by_owner: true, revoked_at: "2026-01-01T00:00:00Z" }), engine)
    ).toBeNull();
  });

  it("ranks the owner's pause, then the automatic pause, then the sign-in state", () => {
    const paused = { ...online, engine_paused_by_owner: true, engine_auto_pause_reason: "wallet_empty" };
    expect(pidashAgentState(machine(paused), engine)?.label).toBe("Open Dash Agent paused by you");
    expect(pidashAgentState(machine({ ...paused, engine_paused_by_owner: false }), engine)?.label).toBe(
      "Open Dash Agent paused: wallet is empty"
    );
    expect(pidashAgentState(machine({ ...online, engine_auto_pause_reason: "brand_new" }), engine)?.label).toBe(
      "Open Dash Agent paused: brand_new"
    );
    expect(pidashAgentState(machine({ ...online, engine_paused_by_owner: false }), engine)).toEqual({
      label: "Open Dash Agent available",
      tone: "success",
    });
  });

  it("reads an offline machine's engine as unavailable", () => {
    expect(
      pidashAgentState(machine({ engine_paused_by_owner: false, engine_sign_in_state: "active" }), engine)
    ).toEqual({
      label: "Open Dash Agent unavailable",
      tone: "neutral",
    });
    expect(pidashAgentState(machine({ online_runner_count: 1 }), engine)?.label).toBe("Open Dash Agent available");
    expect(pidashAgentState(machine({ engine_sign_in_state: "signed_out" }), engine)?.label).toBe(
      "Open Dash Agent signed out"
    );
  });

  it("uses connection and pause state for legacy desktops without engine credentials", () => {
    const legacy = { provisioning: "desktop_bundled", engine_sign_in_state: "never" };
    expect(pidashAgentState(machine({ ...legacy, ...online }), engine)?.label).toBe("Open Dash Agent available");
    expect(pidashAgentState(machine(legacy), engine)?.label).toBe("Open Dash Agent unavailable");
    expect(pidashAgentState(machine({ ...legacy, ...online, engine_paused_by_owner: true }), engine)?.label).toBe(
      "Open Dash Agent paused by you"
    );
    expect(
      pidashAgentState(machine({ ...legacy, ...online, engine_auto_pause_reason: "wallet_empty" }), engine)?.label
    ).toBe("Open Dash Agent paused: wallet is empty");
  });

  it("reads the sign-in state with its expiry", () => {
    const at = { ...online, engine_credential_expires_at: "2026-11-07T00:00:00Z" };
    expect(pidashAgentState(machine({ ...at, engine_sign_in_state: "expiring" }), engine, fmt)?.label).toBe(
      "Open Dash Agent expiring on Nov 7"
    );
    const read = (state: string) =>
      pidashAgentState(machine({ ...online, engine_sign_in_state: state }), engine)?.label;
    expect(read("expiring")).toBe("Open Dash Agent sign-in expiring");
    expect(read("signed_out")).toBe("Open Dash Agent signed out");
    expect(read("expired")).toBe("Open Dash Agent sign-in expired");
    expect(read("never")).toBe("Open Dash Agent not signed in");
    expect(read("active")).toBe("Open Dash Agent available");
  });
});

describe("machineSettings", () => {
  const engine = { hasPidashAgent: true };
  it("offers each engine control only when its field is reported", () => {
    expect(machineSettings(machine(), engine)).toEqual({
      rename: true,
      pause: false,
      teamRuns: false,
    });
    expect(machineSettings(machine({ engine_paused_by_owner: false, engine_team_runs: true }), engine)).toEqual({
      rename: true,
      pause: true,
      teamRuns: true,
    });
    expect(
      machineSettings(machine({ revoked_at: "2026-01-01T00:00:00Z", engine_paused_by_owner: false }), engine)
    ).toEqual({
      rename: false,
      pause: false,
      teamRuns: false,
    });
  });

  it("hides pause and team runs on a machine with no engine runner", () => {
    expect(
      machineSettings(machine({ engine_paused_by_owner: false, engine_team_runs: false }), { hasPidashAgent: false })
    ).toEqual({ rename: true, pause: false, teamRuns: false });
  });
});

describe("replacementCandidate", () => {
  const live = machine({ id: "new", host_label: "box", control_online: true });
  it("pairs an offline machine with a live one of the same hostname", () => {
    const old = machine({ id: "old", host_label: "box" });
    expect(replacementCandidate(old, [old, live])?.id).toBe("new");
    expect(machineIsLive(live)).toBe(true);
  });

  it("skips live, revoked, merged and hostname-less machines and other hosts", () => {
    const others = [live, machine({ id: "far", host_label: "other", control_online: true })];
    expect(replacementCandidate(live, others)).toBeNull();
    expect(replacementCandidate(machine({ id: "a", host_label: "box", revoked_at: "x" }), others)).toBeNull();
    expect(replacementCandidate(machine({ id: "b", host_label: "box", merged_into: "new" }), others)).toBeNull();
    expect(replacementCandidate(machine({ id: "c", host_label: "" }), others)).toBeNull();
    expect(replacementCandidate(machine({ id: "d", host_label: "lonely" }), others)).toBeNull();
  });
});

describe("mergedIntoText", () => {
  it("names the target from the list, else its short id", () => {
    const rows = [machine({ id: "new-machine-id", label: "new box" })];
    expect(mergedIntoText(machine({ merged_into: "new-machine-id" }), rows)).toBe("Merged into new box");
    expect(mergedIntoText(machine({ merged_into: "abcdef0123" }), rows)).toBe("Merged into abcdef01");
    expect(mergedIntoText(machine(), rows)).toBeNull();
  });
});

describe("visibleDevMachines", () => {
  it("hides records that were merged into another machine", () => {
    const active = machine({ id: "active" });
    const revoked = machine({ id: "revoked", revoked_at: "2026-01-01T00:00:00Z" });
    const merged = machine({ id: "merged", revoked_at: "2026-01-01T00:00:00Z", merged_into: "active" });
    expect(isMergedMachine(active)).toBe(false);
    expect(isMergedMachine(revoked)).toBe(false);
    expect(isMergedMachine(merged)).toBe(true);
    expect(visibleDevMachines([active, revoked, merged]).map((row) => row.id)).toEqual(["active", "revoked"]);
  });
});

describe("runnersByMachine", () => {
  it("groups live runners by machine, engines apart from own agents", () => {
    const rows = [
      { id: "e", dev_machine: "m1", provisioning: "desktop_bundled", revoked_at: null },
      { id: "a", dev_machine: "m1", provisioning: "manual", revoked_at: null },
      { id: "gone", dev_machine: "m1", provisioning: "desktop_bundled", revoked_at: "2026-01-01T00:00:00Z" },
      { id: "z", dev_machine: null, provisioning: "manual", revoked_at: null },
    ] as unknown as Runner[];
    const grouped = runnersByMachine(rows);
    expect(grouped.get("m1")?.engines.map((row) => row.id)).toEqual(["e"]);
    expect(grouped.get("m1")?.ownAgents.map((row) => row.id)).toEqual(["a"]);
    expect(grouped.size).toBe(1);
  });
});

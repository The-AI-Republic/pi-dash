// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { DevMachine, Runner } from "@open-dash/api-client";
import { fireEvent, render, screen, within } from "@testing-library/react";
import * as React from "react";
import { describe, expect, it, vi } from "vitest";

import {
  DEV_MACHINES_EMPTY,
  DEV_MACHINES_FAILED,
  DEV_MACHINES_LOADING,
  DevMachinesTable,
  MACHINE_DETAILS_HIDE,
  MACHINE_DETAILS_SHOW,
} from "./DevMachinesTable.js";

function runner(
  id: string,
  machineId: string,
  provisioning: Runner["provisioning"],
  project: string,
  name = `runner-${id}`
): Runner {
  return {
    id,
    name,
    status: "online",
    host_label: "",
    provisioning,
    os: "",
    arch: "",
    runner_version: "",
    dev_metadata: {},
    protocol_version: 4,
    capabilities: [],
    last_heartbeat_at: null,
    owner: "owner",
    dev_machine: machineId,
    dev_machine_detail: null,
    visibility: 0,
    pod: "pod",
    pod_detail: { id: "pod", name: `${project}-pod`, is_default: true, project: "p", project_identifier: project },
    live_state: null,
    enrolled_at: "2026-01-01T00:00:00Z",
    revoked_at: null,
    revoked_reason: "",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
}

function machine(id: string, overrides: Partial<DevMachine> = {}): DevMachine {
  return {
    id,
    host_label: `host-${id}`,
    label: `machine ${id}`,
    visibility: 0,
    runner_count: 0,
    online_runner_count: 0,
    control_online: false,
    status: "registered",
    last_seen_at: null,
    last_heartbeat_at: null,
    revoked_at: null,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

function setup(overrides: Partial<React.ComponentProps<typeof DevMachinesTable>> = {}) {
  const onAction = vi.fn();
  render(
    <DevMachinesTable machines={[machine("one")]} loading={false} failed={false} onAction={onAction} {...overrides} />
  );
  return { onAction };
}

describe("DevMachinesTable", () => {
  it("renders one row per machine with the backend status, counts and actions", () => {
    setup({
      machines: [
        machine("online", { status: "online", control_online: true, online_runner_count: 1, runner_count: 1 }),
        machine("offline", { status: "offline", runner_count: 1 }),
        machine("registered", { status: "registered" }),
        machine("revoked", { status: "revoked", revoked_at: "2026-01-01T00:00:00Z" }),
      ],
    });
    expect(screen.getByText("machine online")).toBeInTheDocument();
    expect(screen.getByText("Online")).toBeInTheDocument();
    expect(screen.getByText("1 active / 1 total")).toBeInTheDocument();
    expect(screen.getByText("Offline")).toBeInTheDocument();
    expect(screen.getByText("Registered")).toBeInTheDocument();
    expect(screen.getByText("Revoked")).toBeInTheDocument();
    expect(screen.getAllByTestId("dev-machine-status-badge")).toHaveLength(4);
    // Three non-revoked machines carry three actions each, the revoked one delete.
    expect(screen.getAllByRole("button", { name: "Rotate" })).toHaveLength(3);
    expect(screen.getAllByRole("button", { name: "Revoke" })).toHaveLength(3);
    expect(screen.getAllByRole("button", { name: "Remove this computer" })).toHaveLength(4);
  });

  it("displays the status received from the backend regardless of runner counts", () => {
    setup({
      machines: [
        machine("online-none", { status: "online", control_online: true, online_runner_count: 0, runner_count: 0 }),
        machine("online-offline-runners", {
          status: "online",
          control_online: true,
          online_runner_count: 0,
          runner_count: 10,
        }),
        machine("online-with-runners", {
          status: "online",
          control_online: true,
          online_runner_count: 2,
          runner_count: 2,
        }),
        machine("offline-with-online-runners", {
          status: "offline",
          control_online: false,
          online_runner_count: 2,
          runner_count: 2,
        }),
      ],
    });
    const badges = screen.getAllByTestId("dev-machine-status-badge").map((node) => node.textContent);
    expect(badges).toEqual(["Online", "Online", "Online", "Offline"]);
    expect(screen.getByText("0 active / 0 total")).toBeInTheDocument();
    expect(screen.getByText("0 active / 10 total")).toBeInTheDocument();
  });

  it("hands the action and its machine to the caller", () => {
    const { onAction } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Rotate" }));
    expect(onAction).toHaveBeenCalledWith("rotate", expect.objectContaining({ id: "one" }));
  });

  it("shows Never for missing timestamps and formatted ones otherwise", () => {
    setup({
      machines: [machine("one", { last_seen_at: "2026-01-01T00:00:00Z", last_heartbeat_at: null })],
      formatTime: () => "Jan 1",
    });
    expect(screen.getByText("Jan 1")).toBeInTheDocument();
    expect(screen.getByText("Never")).toBeInTheDocument();
  });

  it("shows the engine state only for machines with a live engine runner", () => {
    const fields = {
      engine_paused_by_owner: false,
      engine_auto_pause_reason: "",
      control_online: true,
      status: "online" as const,
    };
    setup({
      machines: [
        machine("plain", fields),
        machine("paused", { ...fields, engine_paused_by_owner: true }),
        machine("wallet", { ...fields, engine_auto_pause_reason: "wallet_empty" }),
        machine("away", { ...fields, control_online: false, status: "offline" }),
        machine("removed", fields),
      ],
      runners: [
        runner("e-paused", "paused", "desktop_bundled", "P"),
        runner("e-wallet", "wallet", "desktop_bundled", "P"),
        runner("e-away", "away", "desktop_bundled", "P"),
        { ...runner("e-removed", "removed", "desktop_bundled", "P"), revoked_at: "2026-01-01T00:00:00Z" },
        runner("a-plain", "plain", "manual", "P"),
      ],
    });
    const states = screen.getAllByTestId("dev-machine-engine-state").map((node) => node.textContent);
    expect(states).toEqual([
      "Open Dash Agent paused by you",
      "Open Dash Agent paused: wallet is empty",
      "Open Dash Agent unavailable",
    ]);
  });

  it("expands a row into its engine and own-agent runners", () => {
    const runners = [
      runner("e1", "one", "desktop_bundled", "PROJ"),
      runner("a1", "one", "manual", "WEB", "claude-box"),
      runner("x1", "other", "manual", "WEB", "elsewhere"),
      { ...runner("r1", "one", "manual", "WEB", "gone-agent"), revoked_at: "2026-01-01T00:00:00Z" },
    ];
    setup({ runners });
    expect(screen.queryByTestId("dev-machine-details")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: MACHINE_DETAILS_SHOW }));
    const details = screen.getByTestId("dev-machine-details");
    expect(within(details).getByRole("region", { name: "Open Dash Agent" })).toHaveTextContent("PROJ");
    expect(within(details).getByRole("region", { name: "Own-agent runners" })).toHaveTextContent("claude-box · WEB");
    expect(details).not.toHaveTextContent("elsewhere");
    expect(details).not.toHaveTextContent("gone-agent");
    // An older server reports no engine controls, so only rename is offered.
    expect(within(details).getByRole("button", { name: "Rename" })).toBeInTheDocument();
    expect(within(details).queryByRole("button", { name: "Pause the Open Dash Agent" })).not.toBeInTheDocument();
    expect(within(details).queryByRole("switch")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: MACHINE_DETAILS_HIDE }));
    expect(screen.queryByTestId("dev-machine-details")).not.toBeInTheDocument();
  });

  it("renders no This computer section outside the desktop app", () => {
    // vitest resolves the web platform, which exposes no agent runtime, so
    // the desktop-only section stays out of the expanded row entirely.
    setup({ runners: [runner("e1", "one", "desktop_bundled", "P")] });
    fireEvent.click(screen.getByRole("button", { name: MACHINE_DETAILS_SHOW }));
    expect(screen.getByTestId("dev-machine-details")).toBeInTheDocument();
    expect(screen.queryByTestId("this-computer-section")).not.toBeInTheDocument();
  });

  it("requests engine settings from an expanded row", () => {
    const onSetting = vi.fn();
    const engine: Partial<DevMachine> = {
      engine_paused_by_owner: true,
      engine_auto_pause_reason: "",
      engine_team_runs: false,
      engine_sign_in_state: "expiring",
    };
    setup({ machines: [machine("one", engine)], onSetting, runners: [runner("e1", "one", "desktop_bundled", "P")] });
    fireEvent.click(screen.getByRole("button", { name: MACHINE_DETAILS_SHOW }));
    fireEvent.click(screen.getByRole("button", { name: "Resume the Open Dash Agent" }));
    expect(onSetting).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "pause", paused: false }));
    fireEvent.click(screen.getByRole("switch"));
    expect(onSetting).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "team-runs", enabled: true }));
    // The engine has no sign-in of its own: no machine setting signs it out.
    expect(screen.queryByRole("button", { name: "Sign out Open Dash Agent" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    expect(onSetting).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "rename" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove the Open Dash Agent from P" }));
    expect(onSetting).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: "remove-pidash-agent", runner: expect.objectContaining({ id: "e1" }) })
    );
  });

  it("offers Replaced by for an offline twin of a live machine and hides merged records", () => {
    const onSetting = vi.fn();
    setup({
      onSetting,
      runners: [],
      machines: [
        machine("old", { host_label: "box", runner_count: 1, status: "offline" }),
        machine("new", { host_label: "box", control_online: true, status: "online" }),
        machine("gone", {
          host_label: "box",
          revoked_at: "2026-01-01T00:00:00Z",
          merged_into: "new",
          status: "revoked",
        }),
      ],
    });
    expect(screen.queryByText("machine gone")).not.toBeInTheDocument();
    expect(screen.queryByText("Merged into machine new")).not.toBeInTheDocument();
    const [oldToggle, newToggle] = screen.getAllByRole("button", { name: MACHINE_DETAILS_SHOW });
    fireEvent.click(newToggle as HTMLElement);
    expect(screen.queryByRole("button", { name: /Replaced by/ })).not.toBeInTheDocument();
    fireEvent.click(oldToggle as HTMLElement);
    fireEvent.click(screen.getByRole("button", { name: "Replaced by machine new" }));
    expect(onSetting).toHaveBeenCalledWith(
      expect.objectContaining({
        kind: "replace",
        machine: expect.objectContaining({ id: "old" }),
        target: expect.objectContaining({ id: "new" }),
      })
    );
  });

  it("renders the loading, failed and empty states", () => {
    const props = { machines: undefined, loading: true, failed: false, onAction: vi.fn() };
    const { rerender } = render(<DevMachinesTable {...props} />);
    expect(screen.getByText(DEV_MACHINES_LOADING)).toBeInTheDocument();

    rerender(<DevMachinesTable {...props} loading={false} failed />);
    expect(screen.getByText(DEV_MACHINES_FAILED)).toBeInTheDocument();

    rerender(<DevMachinesTable {...props} loading={false} failed={false} machines={[]} />);
    expect(screen.getByText(DEV_MACHINES_EMPTY)).toBeInTheDocument();
  });
});

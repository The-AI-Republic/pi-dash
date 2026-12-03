// @vitest-environment jsdom
// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const signIn = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("../runtime/service.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../runtime/service.js")>();
  return { ...original, signInPidashAgentExplicitly: signIn };
});

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import type { AgentRuntimeApi, DaemonPidashAgentSignInState } from "../../../core/platform/index.js";
import { ThisComputerSection } from "./ThisComputerSection.js";

interface Fixture {
  machineId?: string | undefined;
  signInState: DaemonPidashAgentSignInState;
  pausedByOwner?: boolean | undefined;
  autoPauseReason?: string | undefined;
  taskRoot: string;
  taskRootIsDefault: boolean;
  warnings: string[];
  helloError?: string | undefined;
  settingsError?: string | undefined;
  setError?: string | undefined;
  picked: string | null;
}

function fixture(overrides: Partial<Fixture> = {}): Fixture {
  return {
    machineId: "one",
    signInState: "never",
    taskRoot: "/tasks",
    taskRootIsDefault: true,
    warnings: [],
    picked: "/picked",
    ...overrides,
  };
}

function fakeRuntime(current: Fixture) {
  const detail = () => ({
    state: "available" as const,
    sign_in_state: current.signInState,
    ...(current.pausedByOwner === undefined ? {} : { paused_by_owner: current.pausedByOwner }),
    ...(current.autoPauseReason === undefined ? {} : { auto_pause_reason: current.autoPauseReason }),
  });
  const settings = () => ({
    task_root: current.taskRoot,
    task_root_is_default: current.taskRootIsDefault,
    warnings: current.warnings,
  });
  return {
    daemonHello: vi.fn(async () => {
      if (current.helloError !== undefined) throw new Error(current.helloError);
      return { machine_id: current.machineId, engine_detail: detail() };
    }),
    engineStatus: vi.fn(async () => detail()),
    engineSettings: vi.fn(async () => {
      if (current.settingsError !== undefined) throw new Error(current.settingsError);
      return settings();
    }),
    setEngineSettings: vi.fn(async (input: { taskRoot: string | null }) => {
      if (current.setError !== undefined) throw new Error(current.setError);
      if (input.taskRoot === null) {
        current.taskRoot = "/default-tasks";
        current.taskRootIsDefault = true;
      } else {
        current.taskRoot = input.taskRoot;
        current.taskRootIsDefault = false;
      }
      return settings();
    }),
    pickFolder: vi.fn(async () => current.picked),
  } as unknown as AgentRuntimeApi & {
    daemonHello: ReturnType<typeof vi.fn>;
    engineStatus: ReturnType<typeof vi.fn>;
    engineSettings: ReturnType<typeof vi.fn>;
    setEngineSettings: ReturnType<typeof vi.fn>;
    pickFolder: ReturnType<typeof vi.fn>;
  };
}

function setup(current: Fixture, props: { machineId?: string; cloud?: boolean } = {}) {
  const runtime = fakeRuntime(current);
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <ThisComputerSection machineId={props.machineId ?? "one"} runtime={runtime} cloud={props.cloud} />
    </QueryClientProvider>
  );
  return { runtime };
}

afterEach(() => {
  resetAppClient();
  signIn.mockReset();
  signIn.mockResolvedValue(undefined);
});

describe("ThisComputerSection", () => {
  it("renders nothing without a runtime, so never outside the desktop app", async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    createAppClient("https://api.test");
    render(
      <QueryClientProvider client={queryClient}>
        <ThisComputerSection machineId="one" />
      </QueryClientProvider>
    );
    await waitFor(() => expect(screen.queryByTestId("this-computer-section")).not.toBeInTheDocument());
  });

  it("renders nothing on another computer's row", async () => {
    const { runtime } = setup(fixture({ machineId: "other" }));
    await waitFor(() => expect(runtime.daemonHello).toHaveBeenCalled());
    expect(screen.queryByTestId("this-computer-section")).not.toBeInTheDocument();
  });

  it("renders nothing when the daemon cannot be reached", async () => {
    const { runtime } = setup(fixture({ helloError: "Pi Dash is not running on this computer" }));
    await waitFor(() => expect(runtime.daemonHello).toHaveBeenCalled());
    expect(screen.queryByTestId("this-computer-section")).not.toBeInTheDocument();
  });

  it.each([
    { signInState: "active", label: "Pi Dash Agent on", button: null },
    { signInState: "expiring", label: "Pi Dash Agent on", button: null },
    { signInState: "paused-owner", label: "Pi Dash Agent paused by you", button: null },
    { signInState: "paused-auto", label: "Pi Dash Agent paused: wallet is empty", button: null },
    { signInState: "never", label: "Pi Dash Agent never turned on", button: "Turn on the Pi Dash Agent" },
    { signInState: "signed_out", label: "Pi Dash Agent signed out", button: "Reconnect the Pi Dash Agent" },
    { signInState: "revoked", label: "Pi Dash Agent sign-in revoked", button: "Reconnect the Pi Dash Agent" },
  ] as const)("shows the %s status with its fix-it button", async ({ signInState, label, button }) => {
    const current = fixture({
      signInState:
        signInState === "paused-owner" || signInState === "paused-auto"
          ? "active"
          : (signInState as Fixture["signInState"]),
      ...(signInState === "paused-owner" ? { pausedByOwner: true } : {}),
      ...(signInState === "paused-auto" ? { autoPauseReason: "wallet_empty" } : {}),
    });
    setup(current);
    expect(await screen.findByTestId("this-computer-section")).toBeInTheDocument();
    expect(screen.getByTestId("this-computer-status")).toHaveTextContent(label);
    if (button === null) {
      expect(screen.queryByRole("button", { name: "Turn on the Pi Dash Agent" })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Reconnect the Pi Dash Agent" })).not.toBeInTheDocument();
    } else {
      expect(screen.getByRole("button", { name: button })).toBeInTheDocument();
    }
  });

  it("turns the agent on from never and refreshes the status", async () => {
    createAppClient("https://api.test");
    const current = fixture({ signInState: "never" });
    const { runtime } = setup(current);
    // The sign-in flips the daemon's state; the section's reload observes it.
    signIn.mockImplementationOnce(async () => {
      current.signInState = "active";
    });
    await userEvent.setup().click(await screen.findByRole("button", { name: "Turn on the Pi Dash Agent" }));
    expect(signIn).toHaveBeenCalledWith(expect.objectContaining({ runtime, cloud: false }));
    await waitFor(() => expect(screen.getByTestId("this-computer-status")).toHaveTextContent("Pi Dash Agent on"));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("reconnects a signed-out agent and passes the cloud flag through", async () => {
    createAppClient("https://api.test");
    const current = fixture({ signInState: "signed_out" });
    const { runtime } = setup(current, { cloud: true });
    await userEvent.setup().click(await screen.findByRole("button", { name: "Reconnect the Pi Dash Agent" }));
    expect(signIn).toHaveBeenCalledWith(expect.objectContaining({ runtime, cloud: true }));
    expect(runtime.daemonHello).toHaveBeenCalled();
  });

  it("shows a refused fix-it in the section instead of dropping it", async () => {
    createAppClient("https://api.test");
    signIn.mockRejectedValueOnce(new Error("engine_silent_renewal_refused"));
    setup(fixture({ signInState: "revoked" }));
    await userEvent.setup().click(await screen.findByRole("button", { name: "Reconnect the Pi Dash Agent" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("engine_silent_renewal_refused");
    expect(screen.getByTestId("this-computer-status")).toHaveTextContent("Pi Dash Agent sign-in revoked");
  });

  it("changes the task folder through the picker", async () => {
    const current = fixture({ signInState: "active", taskRoot: "/tasks", taskRootIsDefault: true });
    const { runtime } = setup(current);
    expect(await screen.findByTestId("this-computer-folder")).toHaveTextContent("/tasks");
    expect(screen.getByTestId("this-computer-folder")).toHaveTextContent("(the default)");
    await userEvent.setup().click(screen.getByRole("button", { name: "Choose folder…" }));
    expect(runtime.pickFolder).toHaveBeenCalledWith("/tasks");
    expect(runtime.setEngineSettings).toHaveBeenCalledWith({ taskRoot: "/picked" });
    await waitFor(() => expect(screen.getByTestId("this-computer-folder")).toHaveTextContent("/picked"));
    expect(screen.getByTestId("this-computer-folder")).not.toHaveTextContent("(the default)");
  });

  it("changes nothing when the picker is dismissed", async () => {
    const { runtime } = setup(fixture({ signInState: "active", picked: null }));
    await screen.findByTestId("this-computer-folder");
    await userEvent.setup().click(screen.getByRole("button", { name: "Choose folder…" }));
    await waitFor(() => expect(runtime.pickFolder).toHaveBeenCalled());
    expect(runtime.setEngineSettings).not.toHaveBeenCalled();
  });

  it("resets the folder to the default", async () => {
    const current = fixture({ signInState: "active", taskRoot: "/custom", taskRootIsDefault: false });
    const { runtime } = setup(current);
    await userEvent.setup().click(await screen.findByRole("button", { name: "Use the default folder" }));
    expect(runtime.setEngineSettings).toHaveBeenCalledWith({ taskRoot: null });
    await waitFor(() => expect(screen.getByTestId("this-computer-folder")).toHaveTextContent("/default-tasks"));
  });

  it("shows a refused folder as-is", async () => {
    setup(fixture({ signInState: "active", setError: "task root must be an absolute path" }));
    await screen.findByTestId("this-computer-folder");
    await userEvent.setup().click(screen.getByRole("button", { name: "Choose folder…" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("task root must be an absolute path");
    expect(screen.getByTestId("this-computer-folder")).toHaveTextContent("/tasks");
  });

  it("retries a folder read that failed", async () => {
    const current = fixture({ signInState: "active", settingsError: "socket busy" });
    const { runtime } = setup(current);
    expect(await screen.findByRole("alert")).toHaveTextContent("socket busy");
    const readsBefore = runtime.engineSettings.mock.calls.length;
    current.settingsError = undefined;
    await userEvent.setup().click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(runtime.engineSettings.mock.calls.length).toBeGreaterThan(readsBefore));
    expect(await screen.findByTestId("this-computer-folder")).toHaveTextContent("/tasks");
  });

  it("shows the daemon's folder warnings", async () => {
    setup(fixture({ signInState: "active", warnings: ["removable drive"] }));
    await screen.findByTestId("this-computer-folder");
    expect(screen.getByText("removable drive")).toBeInTheDocument();
  });
});

// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Sidebar update control (DESK-018): nothing while current, both versions
// named, disabled while downloading, in-place failure with a working retry.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { describe, expect, it, vi } from "vitest";

import type { PendingUpdate } from "../../core/platform/index.js";
import {
  DesktopUpdateControl,
  DesktopUpdateControlView,
  updateControlName,
  updateInstallingHint,
  updateReadyHint,
} from "./DesktopUpdateControl.js";
import type { PendingUpdate as PlatformPendingUpdate, UpdaterApi } from "../../core/platform/index.js";
import { UPDATE_NO_RESTART_TEXT, type UpdaterState } from "./state.js";

// The connected control reads its capability from the platform; the hook's
// own behavior is covered in state.test.tsx.
const harness = vi.hoisted(() => ({
  capability: undefined as UpdaterApi | undefined,
}));

vi.mock("../../core/platform/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../core/platform/index.js")>();
  return {
    ...original,
    platform: {
      get updates() {
        return harness.capability;
      },
    },
  };
});

const WAITING: PendingUpdate = { version: "2.0.0", currentVersion: "1.9.4", installing: false };

function state(overrides: Partial<UpdaterState> = {}): UpdaterState {
  return { update: WAITING, requesting: false, failure: null, install: vi.fn(), ...overrides };
}

function view(value: UpdaterState): React.ReactElement {
  return <DesktopUpdateControlView state={value} />;
}

describe("DesktopUpdateControlView", () => {
  it("renders nothing while no update waits", () => {
    const { container } = render(view(state({ update: null })));
    expect(container).toBeEmptyDOMElement();
  });

  it("names the waiting release and exposes the current one", async () => {
    const user = userEvent.setup();
    render(view(state()));
    const control = screen.getByRole("button", { name: "Update to Open Dash 2.0.0" });
    expect(control).toBeEnabled();
    expect(control).not.toHaveAttribute("aria-busy");
    // The sidebar action is icon-only so it cannot crowd the account row;
    // the release stays on the accessible name rather than visible text.
    expect(control).toHaveTextContent("");
    expect(control).toHaveClass("size-6");
    expect(control).toHaveAccessibleDescription("You are on 1.9.4");
    await user.hover(control);
    expect(await screen.findByText(updateReadyHint("2.0.0", "1.9.4"))).toBeInTheDocument();
    expect(updateReadyHint("2.0.0", "1.9.4")).toContain("1.9.4");
  });

  it("installs on click", async () => {
    const user = userEvent.setup();
    const value = state();
    render(view(value));
    await user.click(screen.getByRole("button", { name: "Update to Open Dash 2.0.0" }));
    expect(value.install).toHaveBeenCalledTimes(1);
  });

  it("disables itself while this page's install runs", () => {
    render(view(state({ requesting: true })));
    const control = screen.getByRole("button", { name: "Update to Open Dash 2.0.0" });
    expect(control).toBeDisabled();
    expect(control).toHaveAttribute("aria-busy", "true");
    expect(screen.getByText(updateInstallingHint("2.0.0"))).toBeInTheDocument();
  });

  it("reads disabled when it mounts mid-download", () => {
    // The shell's installing flag, not page memory, decides this state.
    render(view(state({ update: { ...WAITING, installing: true } })));
    expect(screen.getByRole("button", { name: "Update to Open Dash 2.0.0" })).toBeDisabled();
  });

  it("keeps the installing tooltip reachable when the shell reports a download", async () => {
    // A disabled button is no hover target, so the tooltip anchors to a
    // wrapper around it; otherwise "Installing …" never opens (PIDESKAPP-67).
    const user = userEvent.setup();
    render(view(state({ update: { ...WAITING, installing: true } })));
    const control = screen.getByRole("button", { name: "Update to Pi Dash 2.0.0" });
    expect(control).toBeDisabled();
    await user.hover(control);
    expect(await screen.findByRole("tooltip")).toHaveTextContent(updateInstallingHint("2.0.0"));
  });

  it("keeps the installing tooltip reachable while this page's install runs", async () => {
    // Same busy branch through page memory instead of the shell flag.
    const user = userEvent.setup();
    render(view(state({ requesting: true })));
    const control = screen.getByRole("button", { name: "Update to Pi Dash 2.0.0" });
    expect(control).toBeDisabled();
    await user.hover(control);
    expect(await screen.findByRole("tooltip")).toHaveTextContent(updateInstallingHint("2.0.0"));
  });

  it("reports a failure in place with a retry that installs again", async () => {
    const user = userEvent.setup();
    const value = state({ failure: "signature mismatch" });
    render(view(value));
    expect(screen.getByRole("alert")).toHaveTextContent("signature mismatch");
    // The failed release stays visible and actionable.
    expect(screen.getByRole("button", { name: "Update to Open Dash 2.0.0" })).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(value.install).toHaveBeenCalledTimes(1);
  });

  it("keeps the failure panel out of the account row's width", () => {
    render(view(state({ failure: "signature mismatch" })));
    const control = screen.getByTestId("desktop-update-control");
    const failure = within(control).getByRole("alert");
    expect(control).toHaveClass("relative", "shrink-0");
    expect(failure).toHaveClass("absolute", "w-48");
    expect(failure.parentElement).toBe(control);
  });

  it("builds the accessible name and hints from the versions", () => {
    expect(updateControlName("3.1.0")).toBe("Update to Open Dash 3.1.0");
    expect(updateReadyHint("3.1.0", "3.0.9")).toContain("3.1.0");
    expect(updateReadyHint("3.1.0", "3.0.9")).toContain("3.0.9");
    expect(updateInstallingHint("3.1.0")).toBe("Installing 3.1.0…");
  });

  it("shows release notes in the ready hint when the release carried any", async () => {
    const user = userEvent.setup();
    render(view(state({ update: { ...WAITING, notes: "Fixes the sync race." } })));
    const control = screen.getByRole("button", { name: "Update to Open Dash 2.0.0" });
    await user.hover(control);
    // The tooltip normalizes whitespace, so match the notes themselves;
    // the exact hint format is pinned in the test below.
    expect(await screen.findByText(/Fixes the sync race\./)).toBeInTheDocument();
  });

  it("leaves the ready hint alone when no notes wait", () => {
    expect(updateReadyHint("2.0.0", "1.9.4")).toBe(
      "Update to 2.0.0 — you're on 1.9.4. The app restarts when it's done."
    );
    expect(updateReadyHint("2.0.0", "1.9.4", "  ")).toBe(updateReadyHint("2.0.0", "1.9.4"));
  });
});

describe("DesktopUpdateControl", () => {
  it("renders nothing on a platform without updates (web bundle)", async () => {
    harness.capability = undefined;
    const { container } = render(<DesktopUpdateControl />);
    expect(container).toBeEmptyDOMElement();
  });

  it("renders the waiting update the platform reports", async () => {
    const user = userEvent.setup();
    harness.capability = {
      pending: async () => WAITING as PlatformPendingUpdate,
      install: async () => undefined,
      onAvailable: () => () => undefined,
    };
    render(<DesktopUpdateControl />);
    const control = await screen.findByRole("button", { name: "Update to Open Dash 2.0.0" });
    await user.click(control);
    expect(screen.getByRole("alert")).toHaveTextContent(UPDATE_NO_RESTART_TEXT);
  });
});

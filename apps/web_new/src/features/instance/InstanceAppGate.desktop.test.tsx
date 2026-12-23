// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import { ApiError, type Transport } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Platform } from "../../core/platform/index.js";
import { createAppClient, resetAppClient } from "../../core/api/client.js";
import { InstanceAppGate } from "./InstanceAppGate.js";
import { unreachableDesktopServer } from "./MaintenanceScreen.js";

const platformHarness = vi.hoisted(() => ({
  current: {} as Partial<Platform>,
}));

vi.mock("../../core/platform/index.js", async (importOriginal) => {
  const original = await importOriginal<Record<string, unknown>>();
  return {
    ...original,
    get platform() {
      return platformHarness.current;
    },
  };
});

function networkError(): ApiError {
  return new ApiError({ status: 0, code: "network", message: "Network request failed" });
}

function serverError(): ApiError {
  return new ApiError({ status: 502, code: "http", message: "Request failed with status 502" });
}

function renderGate(transport: Transport): void {
  createAppClient("https://api.test", transport);
  render(
    <QueryClientProvider client={new QueryClient()}>
      <InstanceAppGate>
        <p>workspace content</p>
      </InstanceAppGate>
    </QueryClientProvider>
  );
}

afterEach(() => {
  platformHarness.current = {};
  resetAppClient();
  globalThis.window.history.replaceState(null, "/");
});

describe("unreachableDesktopServer in the desktop shell", () => {
  it("names the API server when the startup read got no HTTP response", () => {
    platformHarness.current = { kind: "desktop", apiOrigin: "https://api.pidash.example.test" };
    expect(unreachableDesktopServer(networkError())).toBe("api.pidash.example.test");
    expect(unreachableDesktopServer(new ApiError({ status: 0, code: "timeout", message: "timed out" }))).toBe(
      "api.pidash.example.test"
    );
  });

  it("keeps the maintenance message when the server answered with an error", () => {
    platformHarness.current = { kind: "desktop", apiOrigin: "https://api.pidash.example.test" };
    expect(unreachableDesktopServer(serverError())).toBeUndefined();
    expect(unreachableDesktopServer(new Error("boom"))).toBeUndefined();
  });
});

describe("InstanceAppGate in the desktop shell", () => {
  it("names the server with a retry route when nothing answered", async () => {
    platformHarness.current = { kind: "desktop", apiOrigin: "https://api.test" };
    renderGate(() => Promise.reject(new TypeError("Network request failed")));
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: "Open Dash could not reach api.test" })).toBeInTheDocument()
    );
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
  });

  it("keeps the maintenance message when the server answered with an error", async () => {
    platformHarness.current = { kind: "desktop", apiOrigin: "https://api.test" };
    renderGate(() =>
      Promise.resolve({
        status: 500,
        url: "https://api.test/api/instances/",
        headers: { get: () => null },
        text: () => Promise.resolve(JSON.stringify({ detail: "down" })),
      })
    );
    await waitFor(() => expect(screen.getByTestId("instance-maintenance")).toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });
});

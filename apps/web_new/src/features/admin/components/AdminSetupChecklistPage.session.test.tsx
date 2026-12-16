// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The checklist against the real API client and a transport that keeps
// the server's two sessions apart: God Mode sign-in sets only the admin
// session, and the app's workspace, project and pod endpoints answer 401
// to it. The in-memory fake in AdminSetupChecklistPage.test.tsx ignores
// sessions, so it cannot show this.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import type { TransportInit, TransportResponse } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { SETUP_APP_SIGN_IN_HREF, resetSetupSingleFlight } from "../setupChecklistApi.js";
import { AdminSetupChecklistPage } from "./AdminSetupChecklistPage.js";

interface Sessions {
  admin: boolean;
  app: boolean;
}

interface Sent {
  method: string;
  path: string;
}

let sessions: Sessions;
let sent: Sent[];

function answer(status: number, body: unknown): TransportResponse {
  return {
    status,
    url: "",
    headers: { get: (name: string) => (name.toLowerCase() === "content-type" ? "application/json" : null) },
    text: async () => JSON.stringify(body),
  };
}

const NOT_AUTHENTICATED = { detail: "Authentication credentials were not provided." };

/** App endpoints take the app session; instance endpoints take the admin session. */
async function transport(url: string, init: TransportInit): Promise<TransportResponse> {
  const path = new URL(url).pathname;
  sent.push({ method: init.method, path });
  if (path.startsWith("/api/instances/")) {
    return sessions.admin ? answer(200, []) : answer(401, NOT_AUTHENTICATED);
  }
  if (!sessions.app) return answer(401, NOT_AUTHENTICATED);
  if (init.method === "GET" && path === "/api/users/me/workspaces/") return answer(200, []);
  return answer(404, { detail: "Not found." });
}

function load(): void {
  cleanup();
  resetSetupSingleFlight();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <AdminSetupChecklistPage />
    </QueryClientProvider>
  );
}

beforeEach(() => {
  sessions = { admin: true, app: false };
  sent = [];
  createAppClient("https://api.test", transport);
});

afterEach(() => {
  cleanup();
  resetAppClient();
});

describe("AdminSetupChecklistPage with the real session split", () => {
  it("sends a God-Mode-only admin to app sign-in and back, and writes nothing", async () => {
    load();
    const panel = await screen.findByTestId("setup-app-sign-in");
    expect(within(panel).getByText(/sign in to open dash first/i)).toBeInTheDocument();
    const link = within(panel).getByRole("link", { name: "Sign in to Open Dash" });
    expect(link).toHaveAttribute("href", SETUP_APP_SIGN_IN_HREF);
    const target = new URL(SETUP_APP_SIGN_IN_HREF, "https://app.test");
    expect(target.pathname).toBe("/");
    expect(target.searchParams.get("next_path")).toBe("/god-mode/setup/");
    expect(screen.queryByText(/could not read this instance/i)).toBeNull();
    expect(document.querySelector("[data-setup-step]")).toBeNull();
    expect(sent.filter((request) => request.method !== "GET")).toEqual([]);
  });

  it("starts the checklist once the same browser also holds an app session", async () => {
    sessions.app = true;
    load();
    await waitFor(() =>
      expect(document.querySelector<HTMLElement>('[data-setup-step="workspace"]')?.dataset.status).toBe("current")
    );
    expect(screen.queryByTestId("setup-app-sign-in")).toBeNull();
    expect(sent).toContainEqual({ method: "GET", path: "/api/users/me/workspaces/" });
  });
});

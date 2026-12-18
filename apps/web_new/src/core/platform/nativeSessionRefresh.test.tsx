// @vitest-environment jsdom
// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Dead-session regression for the desktop native transport (PIDESKAPP-37).
// Rust already refreshed and replayed before the page saw anything, so a
// 401 from the native transport is final: the JS rotation must stand down
// (no second refresh) and the app must bounce to sign-in exactly once with
// the return path kept. A refresh failure with no status (the Rust
// REFRESH_FAILED, which the native transport surfaces as a network
// TypeError) must neither expire the session nor disturb the built-in
// agent's poll: the agent keeps what it had.
import { render } from "@testing-library/react";
import {
  createClient,
  createCloudRefreshMiddleware,
  isApiError,
  type Transport,
  type TransportResponse,
} from "@pidash/api-client";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const navigate = vi.fn();
const routerHarness = vi.hoisted(() => ({ href: "/acme/projects/?tab=2" }));

// Stand-in for the router: navigation is TanStack's own tested behavior.
// What this suite owns is the dead-session decision on top of it.
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({ state: { location: { href: routerHarness.href } }, navigate }),
}));

vi.mock("../../shared/shell/toaster.js", () => ({
  notifyError: vi.fn(),
}));

import { useSessionStore } from "../session/store.js";
import { createSessionMiddleware } from "../session/middleware.js";
import { useSessionExpiredRedirect } from "../../shared/shell/expiredRedirect.js";
import {
  getModelTopUpUrl,
  refreshRuntime,
  resetRuntimeServiceForTests,
  resumeRuntime,
} from "../../features/runners/runtime/service.js";

function Probe(): React.ReactElement | null {
  useSessionExpiredRedirect();
  return null;
}

function stubNativeSession(refresh: boolean): void {
  // cloud-refresh reads the advertisement off the live window; defining the
  // one property keeps the rest of the jsdom window (location, history,
  // document) intact for the redirect hook.
  Object.defineProperty(globalThis.window, "__PIDASH_NATIVE_SESSION__", {
    value: { refresh, strict: true },
    configurable: true,
  });
}

function unstubNativeSession(): void {
  delete (globalThis.window as unknown as Record<string, unknown>).__PIDASH_NATIVE_SESSION__;
}

function answer(status: number, url: string, body = "{}"): TransportResponse {
  return { status, url, headers: { get: () => null }, text: async () => body };
}

function stack(transport: Transport): ReturnType<typeof createClient> {
  return createClient({
    baseUrl: "https://api.test",
    // The app's own order (see core/api/client.ts): expiry outermost, the
    // edition's rotation inside it. The cloud build lists the refresh
    // middleware through the @pidash/edition alias; the OSS build lists
    // none and keeps its expire-on-401 behavior.
    transport,
    middleware: [createSessionMiddleware(), createCloudRefreshMiddleware()],
  });
}

const NATIVE_REFRESH_FAILURE = "Network request failed: session refresh failed";

afterEach(() => {
  navigate.mockClear();
  unstubNativeSession();
  window.history.replaceState({}, "", "/");
  useSessionStore.setState({ status: "unknown", returnUrl: null });
  resetRuntimeServiceForTests();
});

describe("native session refresh (PIDESKAPP-37)", () => {
  it("sends a dead session to sign-in once, with the return path kept", async () => {
    stubNativeSession(true);
    window.history.replaceState({}, "", "/acme/projects/?tab=2");
    const seen: string[] = [];
    const client = stack(async (url) => {
      seen.push(url);
      return answer(401, url);
    });
    await expect(client.getJson("/api/users/me/")).rejects.toMatchObject({ status: 401 });
    // The Rust transport already refreshed: the page must not run a second
    // rotation against the refresh endpoint.
    expect(seen).toEqual(["https://api.test/api/users/me/"]);
    expect(useSessionStore.getState().status).toBe("expired");

    render(<Probe />);
    expect(navigate).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith({ to: "/", search: { next_path: "/acme/projects/?tab=2" } });
  });

  it("keeps the built-in agent through a failed native refresh on its poll", async () => {
    stubNativeSession(true);
    const profile = {
      managed_runner_enabled: true,
      lane: "test",
      base_url: "https://gateway.test",
      model: "model",
      available: true,
      reason_code: "",
      graceful_stop_seconds: 5,
      top_up_url: "https://hub.test/credits",
    };
    let fail = false;
    const client = stack(async (url) => {
      if (fail) throw new TypeError(NATIVE_REFRESH_FAILURE);
      return answer(200, url, JSON.stringify(profile));
    });
    const runtime = {
      discover: vi.fn(async () => ({
        kind: "compatible",
        hello: {
          daemon_version: "1.0.0",
          ipc_version: 3,
          cloud_url: "https://cloud.test",
          account: { user_id: "u1", email: "u1@test", cloud_url: "https://cloud.test" },
          workspaces: [],
          engine: "available",
          engine_detail: { state: "available", sign_in_state: "active" },
        },
      })),
      requestReconnect: vi.fn(async () => undefined),
      loadApprovalModes: vi.fn(async () => ({})),
    };
    resumeRuntime(
      { id: "u1", email: "u1@test", cloudUrl: "https://cloud.test" },
      { client, runtime: runtime as never }
    );

    // The poll succeeds first and remembers the page.
    await refreshRuntime({ client, runtime: runtime as never });
    expect(getModelTopUpUrl()).toBe("https://hub.test/credits");

    // Then the native refresh fails transiently on the same poll.
    fail = true;
    await refreshRuntime({ client, runtime: runtime as never });
    expect(getModelTopUpUrl()).toBe("https://hub.test/credits");
    expect(useSessionStore.getState().status).not.toBe("expired");
    expect(navigate).not.toHaveBeenCalled();
  });

  it("a failed native refresh is a status-less error, never a sign-out", async () => {
    stubNativeSession(true);
    const client = stack(async () => {
      throw new TypeError(NATIVE_REFRESH_FAILURE);
    });
    const error = await client.getJson("/api/users/me/").catch((e: unknown) => e);
    expect(isApiError(error)).toBe(true);
    expect(error).toMatchObject({ status: 0, code: "network" });
    expect(useSessionStore.getState().status).not.toBe("expired");
  });
});

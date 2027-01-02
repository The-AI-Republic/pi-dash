// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { act, render } from "@testing-library/react";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const navigate = vi.fn();
const routerHarness = vi.hoisted(() => ({ href: "/acme/" }));

// Stand-in for the router: navigation is TanStack's own tested behavior.
// What this suite owns is the expired-redirect decision.
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({ state: { location: { href: routerHarness.href } }, navigate }),
}));

vi.mock("./toaster.js", () => ({
  notifyError: vi.fn(),
}));

import { notifyError } from "./toaster.js";
import { createSessionMiddleware } from "../../core/session/middleware.js";
import { useSessionStore } from "../../core/session/store.js";
import { bouncePathname, isBounceExempt, useSessionExpiredRedirect } from "./expiredRedirect.js";

function okResponse(status: number): {
  status: number;
  url: string;
  headers: { get: () => null };
  text: () => Promise<string>;
} {
  return {
    status,
    url: "https://example.test/api/users/me/",
    headers: { get: () => null },
    text: () => Promise.resolve(""),
  };
}

function Probe(): React.ReactElement | null {
  useSessionExpiredRedirect();
  return null;
}

afterEach(() => {
  navigate.mockClear();
  vi.mocked(notifyError).mockClear();
  routerHarness.href = "/acme/";
  useSessionStore.setState({ status: "unknown", returnUrl: null });
});

describe("useSessionExpiredRedirect", () => {
  it("stays put while the session is not expired", () => {
    render(<Probe />);
    expect(navigate).not.toHaveBeenCalled();
    act(() => {
      useSessionStore.getState().markAuthenticated();
    });
    expect(navigate).not.toHaveBeenCalled();
    expect(notifyError).not.toHaveBeenCalled();
  });

  it("sends expired sessions to sign-in once with the kept return path", () => {
    render(<Probe />);
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/issues" });
    });
    expect(notifyError).toHaveBeenCalledWith("Session expired", "Sign in again to continue.");
    expect(navigate).toHaveBeenCalledWith({ to: "/", search: { next_path: "/acme/issues" } });
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/elsewhere" });
    });
    expect(navigate).toHaveBeenCalledTimes(1);
  });

  it("bounces again on a later expiry once the user has signed back in", () => {
    // NEWFRONT-1039: the one-shot notice used to latch for the life of the
    // document, so a session that died a second time left the user on the
    // page with only the failing widgets' own errors.
    render(<Probe />);
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/issues" });
    });
    expect(navigate).toHaveBeenCalledTimes(1);
    act(() => {
      useSessionStore.getState().markAuthenticated();
    });
    routerHarness.href = "/acme/projects/1/issues";
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/projects/1/issues" });
    });
    expect(navigate).toHaveBeenCalledTimes(2);
    expect(navigate).toHaveBeenLastCalledWith({ to: "/", search: { next_path: "/acme/projects/1/issues" } });
    expect(notifyError).toHaveBeenCalledTimes(2);
  });

  it("keeps a burst of expiries to one bounce", () => {
    render(<Probe />);
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/a" });
    });
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/b" });
    });
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/c" });
    });
    expect(navigate).toHaveBeenCalledTimes(1);
  });

  it("falls back to the current location without a kept return path", () => {
    render(<Probe />);
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: null });
    });
    expect(navigate).toHaveBeenCalledWith({ to: "/", search: { next_path: "/acme/" } });
  });

  it("leaves public and auth pages put without even a toast", () => {
    for (const href of [
      "/",
      "/home",
      "/home/",
      "/docs?x=1",
      "/downloads#frag",
      "/pricing/",
      "/login",
      "/login/",
      "/sign-in?next_path=%2Fdocs",
      "/signin",
      "/sign-up",
      "/accounts/sign-up/",
      "/accounts/forgot-password",
      "/accounts/reset-password/",
    ]) {
      routerHarness.href = href;
      const { unmount } = render(<Probe />);
      act(() => {
        useSessionStore.setState({ status: "expired", returnUrl: "/acme/issues" });
      });
      expect(navigate).not.toHaveBeenCalled();
      expect(notifyError).not.toHaveBeenCalled();
      unmount();
      navigate.mockClear();
      vi.mocked(notifyError).mockClear();
      useSessionStore.setState({ status: "unknown", returnUrl: null });
    }
  });

  it("bounces again past an exempt page once the expiry re-fires", () => {
    routerHarness.href = "/home";
    render(<Probe />);
    act(() => {
      useSessionStore.setState({ status: "expired", returnUrl: "/home" });
    });
    expect(navigate).not.toHaveBeenCalled();
    routerHarness.href = "/acme/issues";
    act(() => {
      // A fetch past the exempt page rejects the session again.
      useSessionStore.setState({ status: "expired", returnUrl: "/acme/issues" });
    });
    expect(navigate).toHaveBeenCalledWith({ to: "/", search: { next_path: "/acme/issues" } });
  });

  it("shows no expired notice when a start-up 401 lands before the CLI hand-off signs in", async () => {
    // First desktop launch: a start-up /me read 401s while the CLI hand-off
    // is still in flight, then the hand-off signs the app in.
    render(<Probe />);
    const middleware = createSessionMiddleware();
    await middleware({ method: "GET", url: "https://example.test/api/users/me/", headers: {} }, () =>
      Promise.resolve(okResponse(401))
    );
    act(() => {
      useSessionStore.getState().markAuthenticated();
    });
    expect(useSessionStore.getState().status).toBe("authenticated");
    expect(notifyError).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });
});

describe("bounce address rules", () => {
  it("strips query, fragment and trailing slashes to the root form", () => {
    expect(bouncePathname("/acme/issues?x=1#frag")).toBe("/acme/issues");
    expect(bouncePathname("/login/")).toBe("/login");
    expect(bouncePathname("/")).toBe("/");
    expect(bouncePathname("///")).toBe("/");
  });

  it("exempts only the listed public and auth addresses", () => {
    for (const href of ["/", "/home", "/docs", "/downloads", "/pricing", "/login", "/sign-in", "/signin"]) {
      expect(isBounceExempt(href)).toBe(true);
    }
    expect(isBounceExempt("/sign-up?next_path=%2Fdocs")).toBe(true);
    expect(isBounceExempt("/accounts/forgot-password")).toBe(true);
    expect(isBounceExempt("/acme/issues")).toBe(false);
    expect(isBounceExempt("/login-help")).toBe(false);
    expect(isBounceExempt("/accounts/set-password")).toBe(false);
  });
});

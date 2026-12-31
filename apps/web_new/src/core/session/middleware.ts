// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Session middleware (Data layer page). A 401 from a request made with a
// live session moves the session to the expired state (keeping the return
// URL); the router then sends the user to sign-in. A 401 that belongs to
// a request made before the first sign-in finished (desktop start-up
// while the CLI hand-off is still redeeming its cookie) is not an expired
// session, even when it lands after the sign-in. Only 401 expires the
// session: 403 and other failures surface to their callers untouched.

import type { Middleware } from "@open-dash/api-client";

import { useSessionStore } from "./store.js";

/**
 * Expire the session when the response is a 401. `isActive` answers
 * whether the request was sent with a live session; it is read before
 * the request leaves and again when the 401 lands, so a stale 401 from
 * before a sign-in (or after a sign-out) never expires the session.
 */
export function sessionExpiredMiddleware(onUnauthorized: () => void, isActive: () => boolean = () => true): Middleware {
  return async (request, next) => {
    const activeAtSend = isActive();
    const response = await next(request);
    if (response.status === 401 && activeAtSend && isActive()) {
      onUnauthorized();
    }
    return response;
  };
}

/** The middleware wired into the app client: 401s expire a live session. */
export function createSessionMiddleware(): Middleware {
  return sessionExpiredMiddleware(
    () => {
      useSessionStore.getState().markExpired();
    },
    () => useSessionStore.getState().status === "authenticated"
  );
}

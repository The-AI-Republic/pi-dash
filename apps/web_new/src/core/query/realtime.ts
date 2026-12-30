// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Real-time entry point (Data layer page). Today this is a local fan-out
// stub: the only place that may turn server events into cache patches or
// invalidations. Wiring the server push channel lands here once the open
// question on live issue updates (Q4, investigated by NEWFRONT-27) settles,
// fed by platform.stream underneath.

import type { Unsubscribe } from "../platform/types.js";

export interface RealtimeEvent {
  topic: string;
  payload: unknown;
}

export type RealtimeHandler = (event: RealtimeEvent) => void;

export interface RealtimeHub {
  publish(event: RealtimeEvent): void;
  subscribe(topic: string, handler: RealtimeHandler): Unsubscribe;
}

/** The app's single hub. Features publish through this so the transport
 * (SSE, socket, desktop bridge) can be swapped underneath without touching
 * call sites. */
let appHub: RealtimeHub | null = null;

export function getRealtimeHub(): RealtimeHub {
  if (appHub === null) appHub = createRealtimeHub();
  return appHub;
}

/** Tests only: forget the hub so a suite starts from a clean fan-out. */
export function resetRealtimeHub(): void {
  appHub = null;
}

/** Local fan-out with no transport. Server wiring replaces the inside,
 * never the call sites. */
export function createRealtimeHub(): RealtimeHub {
  const handlers = new Map<string, Set<RealtimeHandler>>();
  return {
    publish: (event) => {
      for (const handler of handlers.get(event.topic) ?? []) {
        handler(event);
      }
    },
    subscribe: (topic, handler) => {
      let set = handlers.get(topic);
      if (!set) {
        set = new Set();
        handlers.set(topic, set);
      }
      set.add(handler);
      return () => {
        set.delete(handler);
        if (set.size === 0) handlers.delete(topic);
      };
    },
  };
}

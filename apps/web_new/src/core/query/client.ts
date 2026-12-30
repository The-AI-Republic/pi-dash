// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Shared TanStack Query client (Data layer page). Feature modules own
// their key factories and queryOptions; every key starts with the
// workspace scope below so a workspace switch or sign-out clears one
// subtree.

import { QueryClient } from "@tanstack/react-query";
import { isRetryable } from "@open-dash/api-client";

/** Default freshness for lists. Reference data uses REFERENCE_STALE_TIME_MS. */
export const LIST_STALE_TIME_MS = 30_000;

/** Freshness for slowly-changing data: states, labels, members, projects. */
export const REFERENCE_STALE_TIME_MS = 5 * 60_000;

/** Root of every feature key: ["ws", workspaceSlug, ...rest]. */
export function workspaceScope(workspaceSlug: string): readonly ["ws", string] {
  return ["ws", workspaceSlug] as const;
}

/** One client per app bootstrap. Features receive it through context. */
export function createQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: LIST_STALE_TIME_MS,
        // No focus/reconnect refetch (parity/specs/issues.md §18,
        // ISS-221): another user's write appears only on reload or the
        // owner's own post-mutation refetch. The agent-status panel's
        // fifteen-second poll (ISS-164) sets its own interval.
        refetchOnWindowFocus: false,
        refetchOnReconnect: false,
        retry: (failureCount, error) => failureCount < 2 && isRetryable(error),
      },
      mutations: {
        retry: false,
      },
    },
  });
}

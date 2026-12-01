// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Sidebar project order (parity/specs/shell.md §4, SHELL-051, plus the
// default-project marker from NEWPIDASH-234). A drop writes the dragged
// row's stored position with one PATCH; the list cache applies it
// optimistically, rolls back on failure with an error toast, and re-reads
// after settling. The same drop also clears the default-pinned marker on
// the default project's user-properties, so the stored order wins from
// then on instead of the pin lifting the default back to the top.

import { useMutation, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { updateProjectUserProperties, type ProjectList, type ProjectUserProperties } from "@pidash/api-client";
import * as React from "react";

import { getAppClient } from "../../../core/api/client.js";
import { applyOptimisticUpdate } from "../../../core/query/optimistic.js";
import { notifyError } from "../../../shared/shell/index.js";
import { mergeSidebarDefaultPinned, readSidebarDefaultPinned } from "../sidebar.js";
import { projectKeys } from "./keys.js";
import { projectPropertiesQueryOptions } from "./tabPreferences.js";

/** Failure title the parity driver reads (SHELL-051). */
export const PROJECT_ORDER_FAILED_TITLE = "Something went wrong";
const PROJECT_ORDER_FAILED_BODY = "The new project order didn't save — the list is back to its previous order.";

/** Failure title when the pinned-default marker does not save. */
export const PROJECT_ORDER_UNPIN_FAILED_TITLE = "Couldn't finish saving your order";
const PROJECT_ORDER_UNPIN_FAILED_BODY =
  "The new order saved, but the pinned state didn't — if the default jumps back to the top, drag again.";

/** Next list cache with the dragged row's stored position applied. */
export function applyProjectOrder(
  previous: ProjectList | undefined,
  projectId: string,
  sortOrder: number
): ProjectList | undefined {
  if (previous === undefined) return undefined;
  return previous.map((row) => (row.id === projectId ? { ...row, sort_order: sortOrder } : row));
}

/** Next props cache with the pinned marker cleared. */
export function applyUnpinnedDefault(
  previous: ProjectUserProperties | undefined
): ProjectUserProperties | undefined {
  if (previous === undefined) return undefined;
  return { ...previous, preferences: mergeSidebarDefaultPinned(previous.preferences) };
}

/**
 * Clear the default-pinned marker on the workspace default's
 * user-properties (NEWPIDASH-234). Best-effort: the stored order already
 * landed, so a failure only toasts — the next drag can retry. Skips when
 * the caller joined no default project, or the marker is already cleared.
 * The default id travels with the drag: the panels read it off the joined
 * list they already hold, so no cache lookup stands between a drop and
 * its marker write.
 */
async function markSidebarDefaultUnpinned(
  queryClient: QueryClient,
  workspaceSlug: string,
  defaultProjectId: string | undefined
): Promise<void> {
  if (defaultProjectId === undefined) return;
  const key = projectKeys.projectProperties(workspaceSlug, defaultProjectId);
  let stored: ProjectUserProperties;
  try {
    stored = await queryClient.ensureQueryData(
      projectPropertiesQueryOptions(getAppClient(), workspaceSlug, defaultProjectId)
    );
  } catch {
    return;
  }
  if (!readSidebarDefaultPinned(stored.preferences)) return;
  const rollback = applyOptimisticUpdate<ProjectUserProperties>(queryClient, key, (previous) =>
    applyUnpinnedDefault(previous)
  );
  try {
    await updateProjectUserProperties(getAppClient(), workspaceSlug, defaultProjectId, {
      preferences: mergeSidebarDefaultPinned(stored.preferences),
    });
    void queryClient.invalidateQueries({ queryKey: key });
  } catch {
    rollback();
    notifyError(PROJECT_ORDER_UNPIN_FAILED_TITLE, PROJECT_ORDER_UNPIN_FAILED_BODY);
  }
}

export interface ProjectOrderInput {
  projectId: string;
  sort_order: number;
}

/**
 * Unpin the workspace default without a sort write, for a committed drop
 * that changes no stored position (NEWPIDASH-234). Best-effort. A
 * committed drop whose stored order already matches the intent writes no
 * position, but still counts as a reorder (dragging the pinned default
 * to the bottom, or any row above it), so the panels unpin without the
 * sort write.
 */
export function useUnpinSidebarDefault(workspaceSlug: string, defaultProjectId: string | undefined) {
  const queryClient = useQueryClient();
  return React.useCallback(() => {
    void markSidebarDefaultUnpinned(queryClient, workspaceSlug, defaultProjectId);
  }, [queryClient, workspaceSlug, defaultProjectId]);
}

/**
 * Persist one dragged row's stored position with rollback on failure. A
 * successful drop also unpins the workspace default (NEWPIDASH-234);
 * pass the joined default's id, or undefined when the member joined none.
 */
export function useUpdateProjectOrder(workspaceSlug: string, defaultProjectId: string | undefined) {
  const queryClient = useQueryClient();
  const key = projectKeys.list(workspaceSlug);
  return useMutation<void, Error, ProjectOrderInput>({
    mutationFn: async (input) => {
      const rollback = applyOptimisticUpdate<ProjectList>(queryClient, key, (previous) =>
        applyProjectOrder(previous, input.projectId, input.sort_order)
      );
      try {
        await updateProjectUserProperties(getAppClient(), workspaceSlug, input.projectId, {
          sort_order: input.sort_order,
        });
      } catch (error) {
        rollback();
        notifyError(PROJECT_ORDER_FAILED_TITLE, PROJECT_ORDER_FAILED_BODY);
        throw error;
      }
      await markSidebarDefaultUnpinned(queryClient, workspaceSlug, defaultProjectId);
    },
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: key });
    },
  });
}

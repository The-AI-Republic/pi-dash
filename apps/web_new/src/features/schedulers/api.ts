// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Scheduler definition data for parity/specs/agents.md §1 (AGT-001–004).
// One workspace-scoped list feeds the catalog and later install flows;
// successful writes invalidate it so live install counts stay authoritative.

import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  createScheduler,
  deleteScheduler,
  getScheduler,
  isApiError,
  listSchedulers,
  updateScheduler,
  type ApiClient,
  type Scheduler,
  type SchedulerCreateInput,
  type SchedulerUpdateInput,
} from "@open-dash/api-client";

import { getAppClient } from "../../core/api/client.js";
import { LIST_STALE_TIME_MS, workspaceScope } from "../../core/query/client.js";
import { notifyError, notifySuccess } from "../../shared/shell/index.js";

export const schedulerKeys = {
  all: (workspaceSlug: string) => [...workspaceScope(workspaceSlug), "schedulers"] as const,
  list: (workspaceSlug: string) => [...schedulerKeys.all(workspaceSlug), "list"] as const,
  detail: (workspaceSlug: string, schedulerId: string) =>
    [...schedulerKeys.all(workspaceSlug), "detail", schedulerId] as const,
};

export function schedulersQueryOptions(client: ApiClient, workspaceSlug: string) {
  return queryOptions({
    queryKey: schedulerKeys.list(workspaceSlug),
    queryFn: () => listSchedulers(client, workspaceSlug),
    staleTime: LIST_STALE_TIME_MS,
  });
}

/** The workspace catalog; `enabled: false` keeps a closed dialog quiet. */
export function useSchedulers(workspaceSlug: string, enabled = true) {
  return useQuery({ ...schedulersQueryOptions(getAppClient(), workspaceSlug), enabled });
}

/** One definition's detail (workspace admin); read when editing a template inline. */
export function schedulerDetailQueryOptions(client: ApiClient, workspaceSlug: string, schedulerId: string) {
  return queryOptions({
    queryKey: schedulerKeys.detail(workspaceSlug, schedulerId),
    queryFn: () => getScheduler(client, workspaceSlug, schedulerId),
    staleTime: LIST_STALE_TIME_MS,
  });
}

export function useSchedulerDetail(workspaceSlug: string, schedulerId: string, enabled = true) {
  return useQuery({ ...schedulerDetailQueryOptions(getAppClient(), workspaceSlug, schedulerId), enabled });
}

export function schedulerFailureMessage(error: unknown): string {
  if (isApiError(error) && error.message.trim() !== "") return error.message;
  return "Check your connection and try again.";
}

export function schedulerFieldError(error: unknown, field: string): string | undefined {
  if (!isApiError(error)) return undefined;
  const messages = error.fields?.[field];
  return messages === undefined || messages.length === 0 ? undefined : messages.join(" ");
}

export function useCreateScheduler(workspaceSlug: string) {
  const queryClient = useQueryClient();
  return useMutation<Scheduler, Error, SchedulerCreateInput>({
    mutationFn: (input) => createScheduler(getAppClient(), workspaceSlug, input),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: schedulerKeys.list(workspaceSlug) });
      notifySuccess("Scheduler created", "The definition is ready to install.");
    },
    onError: (error) => notifyError("Could not create scheduler", schedulerFailureMessage(error)),
  });
}

export interface SchedulerUpdateRequest {
  schedulerId: string;
  input: SchedulerUpdateInput;
}

export interface SchedulerMutationOptions {
  /** Skip the shared notices so a combined save can report its own outcome. */
  silent?: boolean;
}

export function useUpdateScheduler(workspaceSlug: string, options: SchedulerMutationOptions = {}) {
  const queryClient = useQueryClient();
  const silent = options.silent === true;
  return useMutation<Scheduler, Error, SchedulerUpdateRequest>({
    mutationFn: ({ schedulerId, input }) => updateScheduler(getAppClient(), workspaceSlug, schedulerId, input),
    onSuccess: async (_data, { schedulerId }) => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: schedulerKeys.list(workspaceSlug) }),
        queryClient.invalidateQueries({ queryKey: schedulerKeys.detail(workspaceSlug, schedulerId) }),
      ]);
      if (!silent) notifySuccess("Scheduler updated");
    },
    onError: (error) => {
      if (!silent) notifyError("Could not update scheduler", schedulerFailureMessage(error));
    },
  });
}

export function useDeleteScheduler(workspaceSlug: string) {
  const queryClient = useQueryClient();
  return useMutation<number, Error, string>({
    mutationFn: (schedulerId) => deleteScheduler(getAppClient(), workspaceSlug, schedulerId),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: schedulerKeys.list(workspaceSlug) });
      notifySuccess("Scheduler deleted", "Its handle can now be used again.");
    },
    onError: (error) => notifyError("Could not delete scheduler", schedulerFailureMessage(error)),
  });
}

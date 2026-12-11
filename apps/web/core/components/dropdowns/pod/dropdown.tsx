/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useEffect } from "react";
import useSWR from "swr";
// pi dash imports
import { PodService, RunnerService } from "@pi-dash/services";
import type { IPod, IRunner } from "@pi-dash/types";
// local imports
import type { TPodDropdownBaseProps } from "./base";
import { PodDropdownBase } from "./base";

const podService = new PodService();
const runnerService = new RunnerService();

type TPodDropdownProps = Omit<TPodDropdownBaseProps, "pods" | "isInitializing"> & {
  projectId: string | undefined;
  /** When true (work-item creation), pre-select the project's default pod so
   * every new issue is pinned to a concrete pod rather than left to the
   * server-side fallback. */
  isForWorkItemCreation?: boolean;
  /** Issue id for `assignable_for` eligibility (§7.4); "new" for the create form. */
  assignableFor?: string;
};

export function PodDropdown(props: TPodDropdownProps) {
  const { projectId, isForWorkItemCreation, assignableFor, value, onChange } = props;
  // Pods are project-scoped; key the cache by project so switching the issue's
  // project refetches the right list.
  const { data: pods, isLoading } = useSWR<IPod[]>(
    projectId ? ["issue-pods", projectId] : null,
    projectId ? () => podService.list(undefined, projectId) : null
  );
  const { data: runners } = useSWR<IRunner[]>(
    projectId ? ["issue-runners", projectId, assignableFor ?? ""] : null,
    projectId
      ? () =>
          runnerService.list(undefined, projectId, assignableFor ?? (props.isForWorkItemCreation ? "new" : undefined))
      : null
  );

  // Pre-select the project's default pod on create whenever the field is empty
  // and pods are loaded. Gating on `value` (not a once-only ref) means a
  // project switch or "create more" reset — which clears assigned_pod_id back
  // to null — re-defaults to the NEW project's pod instead of leaving it blank
  // or stranding the previous project's pod. The dropdown has no clear action,
  // so `value` only goes null via those resets, never by user intent → no loop.
  useEffect(() => {
    if (!isForWorkItemCreation || value || !pods?.length) return;
    const defaultPod = pods.find((pod) => pod.is_default) ?? pods[0];
    if (defaultPod) onChange(`pod:${defaultPod.id}`);
  }, [isForWorkItemCreation, value, pods, onChange]);

  return <PodDropdownBase {...props} pods={pods ?? []} runners={runners ?? []} isInitializing={isLoading} />;
}

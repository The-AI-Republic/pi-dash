/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useContext } from "react";
// mobx store
import { StoreContext } from "@/lib/store-context";
// mobx store
import type { IEstimatePoint } from "@/store/estimates/estimate-point";

export const useEstimatePoint = (
  estimateId: string | undefined,
  estimatePointId: string | undefined
): IEstimatePoint => {
  const context = useContext(StoreContext);
  if (context === undefined) throw new Error("useEstimatePoint must be used within StoreProvider");
  if (!estimateId || !estimatePointId) return {} as IEstimatePoint;

  return context.projectEstimate.estimates?.[estimateId]?.estimatePoints?.[estimatePointId] || {};
};

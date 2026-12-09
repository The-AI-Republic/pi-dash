/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/space) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useContext } from "react";
// lib
import { StoreContext } from "@/lib/store-provider";
// store
import type { PublishStore } from "@/store/publish/publish.store";

export const usePublish = (anchor: string): PublishStore => {
  const context = useContext(StoreContext);
  if (context === undefined) throw new Error("usePublish must be used within StoreProvider");
  return context.publishList.publishMap?.[anchor] ?? {};
};

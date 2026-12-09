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
import type { IProjectInboxStore } from "@/pi-dash-web/store/project-inbox.store";

export const useProjectInbox = (): IProjectInboxStore => {
  const context = useContext(StoreContext);
  if (context === undefined) throw new Error("useProjectInbox must be used within StoreProvider");
  return context.projectInbox;
};

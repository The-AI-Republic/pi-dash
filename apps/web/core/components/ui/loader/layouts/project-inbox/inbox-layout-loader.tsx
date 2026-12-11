/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import React from "react";
// ui
import { Loader } from "@pi-dash/ui";
import { InboxSidebarLoader } from "./inbox-sidebar-loader";

export function InboxLayoutLoader() {
  return (
    <div className="relative flex h-full w-full overflow-hidden">
      <div className="h-full w-2/6 flex-shrink-0 border-r border-strong">
        <InboxSidebarLoader />
      </div>
      <div className="w-4/6">
        <Loader className="flex h-full flex-col gap-5 p-5">
          <div className="space-y-2">
            <Loader.Item height="30px" width="40%" />
            <Loader.Item height="15px" width="60%" />
            <Loader.Item height="15px" width="60%" />
            <Loader.Item height="15px" width="40%" />
          </div>
          <Loader.Item height="150px" />
        </Loader>
      </div>
    </div>
  );
}

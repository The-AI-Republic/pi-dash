/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { range } from "lodash-es";
// ui
import { Loader } from "@pi-dash/ui";

export function RecentActivityWidgetLoader() {
  return (
    <Loader className="space-y-6 rounded-xl px-2">
      {range(5).map((index) => (
        <div key={index} className="flex items-start gap-3.5">
          <div className="flex-shrink-0">
            <Loader.Item height="32px" width="32px" />
          </div>
          <div className="my-auto w-full flex-shrink-0 space-y-3">
            <Loader.Item height="15px" width="70%" />
          </div>
        </div>
      ))}
    </Loader>
  );
}

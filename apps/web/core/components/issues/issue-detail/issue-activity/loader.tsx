/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// pi dash imports
import { Loader } from "@pi-dash/ui";

export function IssueActivityLoader() {
  return (
    <Loader className="space-y-8">
      <div className="flex items-start gap-3">
        <Loader.Item className="shrink-0" height="28px" width="28px" />
        <div className="w-full space-y-2">
          <Loader.Item height="8px" width="60%" />
          <Loader.Item height="8px" width="40%" />
          <Loader.Item height="10px" width="100%" />
        </div>
      </div>
      <div className="flex items-start gap-3">
        <Loader.Item className="shrink-0" height="28px" width="28px" />
        <div className="w-full space-y-2">
          <Loader.Item height="8px" width="40%" />
          <Loader.Item height="8px" width="60%" />
          <Loader.Item height="10px" width="80%" />
        </div>
      </div>
      <div className="flex items-start gap-3">
        <Loader.Item className="shrink-0" height="28px" width="28px" />
        <div className="w-full space-y-2">
          <Loader.Item height="8px" width="60%" />
          <Loader.Item height="8px" width="40%" />
          <Loader.Item height="10px" width="100%" />
        </div>
      </div>
    </Loader>
  );
}

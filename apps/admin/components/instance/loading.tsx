/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/admin) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { PiSymbol } from "@pi-dash/propel/icons";

export function InstanceLoading() {
  return (
    <div className="flex items-center justify-center">
      <PiSymbol className="h-6 w-auto animate-pulse text-primary sm:h-11" />
    </div>
  );
}

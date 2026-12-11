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

export function HomeLoader() {
  return (
    <>
      {range(3).map((index) => (
        <div key={index}>
          <div className="mb-2">
            <div className="mb-4 text-14 font-semibold text-tertiary">
              <Loader.Item height="20px" width="100px" />
            </div>
            <Loader className="flex h-[110px] w-full items-center justify-center gap-2 rounded-sm text-placeholder">
              <Loader.Item height="100%" width="100%" />
            </Loader>
          </div>
        </div>
      ))}
    </>
  );
}

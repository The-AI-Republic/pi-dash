/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { range } from "lodash-es";
import { useTranslation } from "@pi-dash/i18n";
export function APITokenSettingsLoader() {
  const { t } = useTranslation();
  return (
    <section className="w-full overflow-y-auto" data-testid="api-tokens-loader">
      <div className="mb-2 flex items-center justify-between border-b border-subtle pb-3.5">
        <h3 className="text-18 font-medium">{t("Personal Access Tokens")}</h3>
        <span className="h-8 w-28 rounded-sm bg-layer-1" />
      </div>
      <div className="divide-y-[0.5px] divide-subtle-1">
        {range(2).map((i) => (
          <div key={i} className="flex flex-col gap-2 py-3">
            <div className="flex items-center gap-2">
              <span className="h-5 w-28 rounded-sm bg-layer-1" />
              <span className="h-5 w-16 rounded-sm bg-layer-1" />
            </div>
            <span className="h-5 w-36 rounded-sm bg-layer-1" />
          </div>
        ))}
      </div>
    </section>
  );
}

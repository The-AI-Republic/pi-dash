/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useTranslation } from "@pi-dash/i18n";
// helpers
import { truncateText } from "@pi-dash/utils";

type Props = { view: { key: string; i18n_label: string } };

export const GlobalDefaultViewListItem = observer(function GlobalDefaultViewListItem(props: Props) {
  const { view } = props;
  // router
  const { workspaceSlug } = useParams();
  const { t } = useTranslation();

  return (
    <div className="group border-b border-subtle hover:bg-surface-2">
      <Link href={`/${workspaceSlug}/workspace-views/${view.key}`}>
        <div className="relative flex h-[52px] w-full items-center justify-between rounded-sm px-5 py-4">
          <div className="flex w-full items-center justify-between">
            <div className="flex items-center gap-4">
              <div className="flex flex-col">
                <p className="truncate text-13 leading-4 font-medium">{truncateText(t(view.i18n_label), 75)}</p>
              </div>
            </div>
          </div>
        </div>
      </Link>
    </div>
  );
});

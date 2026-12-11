/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { cn } from "@pi-dash/utils";

type Props = {
  icon: React.ReactNode;
  title: string;
  description?: string;
  actionElement?: React.ReactNode;
  customClassName?: string;
};

export function SectionEmptyState(props: Props) {
  const { title, description, icon, actionElement, customClassName } = props;
  return (
    <div
      className={cn(
        "flex flex-col items-center justify-center gap-4 rounded-md border border-subtle p-10",
        customClassName
      )}
    >
      <div className="flex flex-col items-center gap-2">
        <div className="flex size-8 items-center justify-center rounded-sm bg-layer-1">{icon}</div>
        <span className="text-13 font-medium">{title}</span>
        {description && <span className="text-11 text-tertiary">{description}</span>}
      </div>
      {actionElement && <>{actionElement}</>}
    </div>
  );
}

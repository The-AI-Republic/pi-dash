/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import React from "react";
import Link from "next/link";
// pi dash imports
import { cn } from "@pi-dash/utils";
import type { LucideIcon } from "lucide-react";
import type { ISvgIcons } from "@pi-dash/propel/icons";

type Props = {
  isActive: boolean;
  label: React.ReactNode;
} & ({ as: "button"; onClick: () => void } | { as: "link"; href: string }) &
  (
    | {
        icon: LucideIcon | React.FC<ISvgIcons>;
      }
    | { iconNode: React.ReactElement }
  );

export function SettingsSidebarItem(props: Props) {
  const { as, isActive, label } = props;
  // common class
  const className = cn(
    "flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-body-sm-medium text-secondary transition-colors",
    {
      "bg-layer-transparent-selected text-primary": isActive,
      "hover:bg-layer-transparent-hover": !isActive,
    }
  );
  // common content
  const content = (
    <>
      {"icon" in props ? (
        // Guard against a missing icon: rendering `<undefined />` throws React
        // error #130 and white-screens the whole settings area. Degrade to no
        // icon instead.
        <span className="grid size-4 shrink-0 place-items-center">
          {props.icon ? <props.icon className="size-3.5" /> : null}
        </span>
      ) : (
        props.iconNode
      )}
      <span className="truncate">{label}</span>
    </>
  );

  if (as === "button") {
    return (
      <button type="button" className={className} onClick={props.onClick}>
        {content}
      </button>
    );
  }

  return (
    <Link className={className} href={props.href}>
      {content}
    </Link>
  );
}

/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import React from "react";
import { observer } from "mobx-react";
import { Layers } from "lucide-react";
// pi dash imports
import type { IProjectView } from "@pi-dash/types";
// local imports
import { PowerKMenuBuilder } from "./builder";

type Props = {
  views: IProjectView[];
  onSelect: (view: IProjectView) => void;
};

export const PowerKViewsMenu = observer(function PowerKViewsMenu({ views, onSelect }: Props) {
  return (
    <PowerKMenuBuilder
      items={views}
      getKey={(view) => view.id}
      getIcon={() => Layers}
      getValue={(view) => view.name}
      getLabel={(view) => view.name}
      onSelect={onSelect}
      emptyText="No views found"
    />
  );
});

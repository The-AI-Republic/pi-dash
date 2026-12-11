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
// pi dash imports
import type { IIssueLabel } from "@pi-dash/types";
// local imports
import { PowerKMenuBuilder } from "./builder";

type Props = {
  labels: IIssueLabel[];
  onSelect: (label: IIssueLabel) => void;
  value?: string[];
};

export const PowerKLabelsMenu = observer(function PowerKLabelsMenu({ labels, onSelect, value }: Props) {
  return (
    <PowerKMenuBuilder
      items={labels}
      getIconNode={(label) => (
        <span className="grid size-3.5 shrink-0 place-items-center">
          <span className="size-2.5 rounded-full" style={{ backgroundColor: label.color }} />
        </span>
      )}
      getKey={(label) => label.id}
      getValue={(label) => label.name}
      getLabel={(label) => label.name}
      isSelected={(label) => !!value?.includes(label.id)}
      onSelect={onSelect}
      emptyText="No labels found"
    />
  );
});

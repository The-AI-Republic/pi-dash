// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Empty pages collection (parity/specs/pages.md §3.7, PAGE-019). The
// archived tab cannot be created into, so it carries no action, except
// when the collection read failed: that always falls through to the
// ordinary empty state (§2.7), and a guest's action stays disabled (§2.5).

import { EmptyState } from "@open-dash/kit";
import * as React from "react";

export interface PagesEmptyStateProps {
  archived: boolean;
  canCreate: boolean;
  onCreate: () => void;
  /** Failed reads keep the create action enabled (§2.7). */
  readFailed?: boolean;
}

export function PagesEmptyState({
  archived,
  canCreate,
  onCreate,
  readFailed = false,
}: PagesEmptyStateProps): React.ReactElement {
  const shelved = archived && !readFailed;
  return (
    <div data-testid="pages-empty-state">
      <EmptyState
        variant="detailed"
        art={{ category: "general", type: "empty" }}
        title={shelved ? "No archived pages yet" : "No pages in this project yet"}
        description={
          shelved
            ? "Pages you archive will be kept here."
            : "Write a page to capture context, plans and decisions beside your work."
        }
        {...(shelved
          ? {}
          : {
              primaryAction: {
                label: "Create your first Page",
                onSelect: onCreate,
                disabled: !canCreate,
              },
            })}
      />
    </div>
  );
}

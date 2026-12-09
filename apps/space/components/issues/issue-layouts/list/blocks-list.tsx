/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/space) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import type { MutableRefObject } from "react";
// types
import type { IIssueDisplayProperties } from "@pi-dash/types";
import { IssueBlock } from "./block";

interface Props {
  issueIds: string[] | undefined;
  groupId: string;
  displayProperties?: IIssueDisplayProperties;
  containerRef: MutableRefObject<HTMLDivElement | null>;
}

export function IssueBlocksList(props: Props) {
  const { issueIds = [], groupId, displayProperties } = props;

  return (
    <div className="relative size-full">
      {issueIds?.map((issueId) => (
        <IssueBlock key={issueId} issueId={issueId} displayProperties={displayProperties} groupId={groupId} />
      ))}
    </div>
  );
}

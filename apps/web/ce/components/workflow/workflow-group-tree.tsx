/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

/* eslint-disable @typescript-eslint/no-unused-vars */
import type { TIssueGroupByOptions } from "@pi-dash/types";

type Props = {
  groupBy?: TIssueGroupByOptions;
  groupId: string | undefined;
};

export function WorkFlowGroupTree(props: Props) {
  return <></>;
}

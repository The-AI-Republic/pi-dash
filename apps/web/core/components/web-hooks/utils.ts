/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// helpers
import type { IWebhook, IWorkspace } from "@pi-dash/types";
import { renderFormattedPayloadDate } from "@pi-dash/utils";
// types

export const getCurrentHookAsCSV = (
  currentWorkspace: IWorkspace | null,
  webhook: IWebhook | undefined,
  secretKey: string | undefined
) => ({
  id: webhook?.id || "",
  url: webhook?.url || "",
  created_at: renderFormattedPayloadDate(webhook?.created_at || "") ?? "",
  updated_at: renderFormattedPayloadDate(webhook?.updated_at || "") ?? "",
  is_active: webhook?.is_active?.toString() || "",
  secret_key: secretKey || "",
  project: webhook?.project?.toString() || "",
  issue: webhook?.issue?.toString() || "",
  module: webhook?.module?.toString() || "",
  cycle: webhook?.cycle?.toString() || "",
  issue_comment: webhook?.issue_comment?.toString() || "",
  workspace: currentWorkspace?.name || "",
});

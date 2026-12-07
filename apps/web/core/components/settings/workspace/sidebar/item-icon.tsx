/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import type { LucideIcon } from "lucide-react";
import { ArrowUpToLine, Blocks, Building, CreditCard, Users, Webhook } from "lucide-react";
// pi dash imports
import type { ISvgIcons } from "@pi-dash/propel/icons";
import type { TWorkspaceSettingsTabs } from "@pi-dash/types";

export const WORKSPACE_SETTINGS_ICONS: Record<TWorkspaceSettingsTabs, LucideIcon | React.FC<ISvgIcons>> = {
  general: Building,
  members: Users,
  export: ArrowUpToLine,
  "billing-and-plans": CreditCard,
  webhooks: Webhook,
  integrations: Blocks,
};

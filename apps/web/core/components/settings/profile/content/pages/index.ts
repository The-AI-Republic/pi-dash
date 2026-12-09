/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { lazy } from "react";
// pi dash imports
import type { TProfileSettingsTabs } from "@pi-dash/types";

export const PROFILE_SETTINGS_PAGES_MAP: Record<TProfileSettingsTabs, React.LazyExoticComponent<React.FC>> = {
  general: lazy(() => import("./general").then((m) => ({ default: m.GeneralProfileSettings }))),
  preferences: lazy(() => import("./preferences").then((m) => ({ default: m.PreferencesProfileSettings }))),
  "ai-assistant": lazy(() => import("./ai-assistant").then((m) => ({ default: m.AIAssistantProfileSettings }))),
  "auto-project-management": lazy(() =>
    import("./auto-project-management").then((m) => ({ default: m.AutoProjectManagementSettings }))
  ),
  notifications: lazy(() => import("./notifications").then((m) => ({ default: m.NotificationsProfileSettings }))),
  security: lazy(() => import("./security").then((m) => ({ default: m.SecurityProfileSettings }))),
  activity: lazy(() => import("./activity").then((m) => ({ default: m.ActivityProfileSettings }))),
  integrations: lazy(() => import("./integrations").then((m) => ({ default: m.IntegrationsProfileSettings }))),
  "api-tokens": lazy(() => import("./api-tokens").then((m) => ({ default: m.APITokensProfileSettings }))),
};

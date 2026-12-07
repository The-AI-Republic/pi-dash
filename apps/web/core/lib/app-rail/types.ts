/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

/**
 * Type definitions for app-rail visibility context
 */

export interface IAppRailVisibilityContext {
  /**
   * Whether the app rail is enabled
   */
  isEnabled: boolean;

  /**
   * Whether the app rail is collapsed (user preference from localStorage)
   */
  isCollapsed: boolean;

  /**
   * Computed property: whether the app rail should actually render
   * True only if isEnabled && !isCollapsed
   */
  shouldRenderAppRail: boolean;

  /**
   * Toggle the collapse state of the app rail
   */
  toggleAppRail: () => void;
}

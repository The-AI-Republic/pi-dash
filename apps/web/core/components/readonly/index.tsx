/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// Readonly components for displaying single values instead of interactive dropdowns
// These components handle their own data fetching using internal hooks
export { ReadonlyState, type TReadonlyStateProps } from "./state";
export { ReadonlyPriority, type TReadonlyPriorityProps } from "./priority";
export { ReadonlyMember, type TReadonlyMemberProps } from "./member";
export { ReadonlyLabels, type TReadonlyLabelsProps } from "./labels";
export { ReadonlyCycle, type TReadonlyCycleProps } from "./cycle";
export { ReadonlyDate, type TReadonlyDateProps } from "./date";
export { ReadonlyEstimate, type TReadonlyEstimateProps } from "./estimate";
export { ReadonlyModule, type TReadonlyModuleProps } from "./module";

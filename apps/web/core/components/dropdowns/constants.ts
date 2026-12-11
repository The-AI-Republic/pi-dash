/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// types
import type { TButtonVariants } from "./types";

export const BORDER_BUTTON_VARIANTS: TButtonVariants[] = ["border-with-text", "border-without-text"];

export const BACKGROUND_BUTTON_VARIANTS: TButtonVariants[] = ["background-with-text", "background-without-text"];

export const TRANSPARENT_BUTTON_VARIANTS: TButtonVariants[] = ["transparent-with-text", "transparent-without-text"];

export const BUTTON_VARIANTS_WITHOUT_TEXT: TButtonVariants[] = [
  "border-without-text",
  "background-without-text",
  "transparent-without-text",
];

export const BUTTON_VARIANTS_WITH_TEXT: TButtonVariants[] = [
  "border-with-text",
  "background-with-text",
  "transparent-with-text",
];

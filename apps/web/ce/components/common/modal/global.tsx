/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";

type TGlobalModalsProps = {
  workspaceSlug: string;
};

/**
 * GlobalModals component manages all workspace-level modals across Pi Dash applications.
 *
 * No modals are mounted here in the community edition at the moment; this stays
 * as the extension point the enterprise overlay builds on.
 */
export const GlobalModals = observer(function GlobalModals(_props: TGlobalModalsProps) {
  return null;
});

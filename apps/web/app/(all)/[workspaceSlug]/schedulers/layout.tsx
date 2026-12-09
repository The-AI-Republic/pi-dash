/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import { Outlet } from "react-router";
import { EUserPermissions, EUserPermissionsLevel } from "@pi-dash/constants";
import { NotAuthorizedView } from "@/components/auth-screens/not-authorized-view";
import { useUserPermissions } from "@/hooks/store/user";

/**
 * Wrapper for the ``/:workspaceSlug/schedulers/*`` routes. Any active
 * workspace member can *view* scheduler definitions (so the project-side
 * install picker has something to populate); workspace-admin checks gate
 * mutations on the page itself.
 *
 * The parent (projects) layout already provides the WorkspaceShell (sidebar +
 * main); this layout must NOT wrap in a second one or the workspace sidebar
 * mirrors into the content area.
 */
const SchedulersLayout = observer(function SchedulersLayout() {
  const { workspaceUserInfo, allowPermissions } = useUserPermissions();

  const canView = allowPermissions(
    [EUserPermissions.ADMIN, EUserPermissions.MEMBER, EUserPermissions.GUEST],
    EUserPermissionsLevel.WORKSPACE
  );

  if (workspaceUserInfo && !canView) {
    return (
      <div className="flex-1 overflow-auto">
        <NotAuthorizedView section="general" className="h-auto" />
      </div>
    );
  }

  return (
    <div className="flex-1 overflow-auto">
      <Outlet />
    </div>
  );
});

export default SchedulersLayout;

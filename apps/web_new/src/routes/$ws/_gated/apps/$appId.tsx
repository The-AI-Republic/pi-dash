// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Workspace app detail route (cloud Apps catalog). Thin: the same
// edition gate as the catalog route, so every build that does not
// declare the Apps area answers NotFound. Reads fetch on mount inside
// the view; no loader caches a first failure.
import { createFileRoute } from "@tanstack/react-router";
import * as React from "react";

import { APPS_CATALOG_ROUTE_PATH, edition, isEditionRouteEnabled } from "../../../../core/edition/index.js";
import { AppDetailView } from "../../../../features/openhub/components/AppDetailView.js";
import { NotFoundPage } from "../../../../shared/shell/index.js";

export const Route = createFileRoute("/$ws/_gated/apps/$appId")({
  component: AppDetailRoute,
});

function AppDetailRoute(): React.ReactElement {
  const { ws, appId } = Route.useParams();
  if (!isEditionRouteEnabled(edition, APPS_CATALOG_ROUTE_PATH)) {
    return <NotFoundPage />;
  }
  return <AppDetailView key={`${ws}:${appId}`} workspaceSlug={ws} appId={appId} />;
}

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Features tab (PSET-001/PSET-004) — the five project switches on one
// page, each row writing its own boolean from the already-loaded row.

import { createFileRoute } from "@tanstack/react-router";
import * as React from "react";

import type { ProjectSettingsScreen as ProjectSettingsScreenComponent } from "../../../../../../../features/project-settings/components/ProjectSettingsScreen.js";

// Deferred (size gate): the eager route definition carries the address;
// the settings shell and its switches ride a chunk. The list takes no
// props, so it needs no cast: the lazy component renders as-is.
const ProjectFeaturesSettingsList = React.lazy(() =>
  import("../../../../../../../features/project-features/components/ProjectFeaturesSettingsList.js").then((module) => ({
    default: module.ProjectFeaturesSettingsList,
  }))
);
const ProjectSettingsScreen = React.lazy(() =>
  import("../../../../../../../features/project-settings/components/ProjectSettingsScreen.js").then((module) => ({
    default: module.ProjectSettingsScreen,
  }))
) as typeof ProjectSettingsScreenComponent;

export const Route = createFileRoute("/$ws/_gated/settings/projects/$projectId/features/")({
  component: SettingsRouteComponent,
});

function SettingsRouteComponent(): React.ReactElement {
  const { ws, projectId } = Route.useParams();
  return (
    <React.Suspense fallback={null}>
      <ProjectSettingsScreen workspaceSlug={ws} projectId={projectId} tabKey="features">
        <ProjectFeaturesSettingsList />
      </ProjectSettingsScreen>
    </React.Suspense>
  );
}

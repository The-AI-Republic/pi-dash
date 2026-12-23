// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Issue Execution tab leaf (PSET-009): the automated-run policy page.
// Project members read the policy on a dimmed, inert form; only admins
// edit it, matching General. No loader prefetch by design — the form
// loads client-side so the skeleton renders while pending.

import { createFileRoute } from "@tanstack/react-router";
import * as React from "react";

import {
  ProjectSettingsIssueExecutionTab,
  ProjectSettingsScreen,
} from "../../../../../../features/project-settings/index.js";

export const Route = createFileRoute("/$ws/_gated/settings/projects/$projectId/issue-execution")({
  component: SettingsRouteComponent,
});

function SettingsRouteComponent(): React.ReactElement {
  const { ws, projectId } = Route.useParams();
  return (
    <ProjectSettingsScreen workspaceSlug={ws} projectId={projectId} tabKey="issue_execution">
      <ProjectSettingsIssueExecutionTab workspaceSlug={ws} projectId={projectId} />
    </ProjectSettingsScreen>
  );
}

// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Overview screen container (NEWFRONT-540, RUN-002). One component for both
// scopes: it resolves the area from context, loads the table's data and the
// title, and renders the table. Kept out of the route file so a unit test can
// mount it with a stub area.

import * as React from "react";

import { platform } from "../../../core/platform/index.js";
import { useDocumentHead } from "../../../shared/shell/index.js";
import { AddRunnerEntry } from "../addRunner/AddRunnerEntry.js";
import { useRunnersArea } from "../area.js";
import { useRunnersOverview } from "../useOverview.js";
import { CliSetupPanel } from "./CliSetupPanel.js";
import { RunnersOverview } from "./RunnersOverview.js";

/** Page title: the canonical area name (D27, RUN-005). */
export const RUNNERS_PAGE_TITLE = "AI Workers";

export interface RunnersOverviewScreenProps {
  workspaceSlug: string;
  /** Workspace name for the tab title; omitted outside a loaded workspace. */
  workspaceName?: string | undefined;
}

export function runnersDocumentTitle(workspaceName: string | undefined): string {
  return workspaceName === undefined ? RUNNERS_PAGE_TITLE : `${workspaceName} - ${RUNNERS_PAGE_TITLE}`;
}

export function RunnersOverviewScreen({
  workspaceSlug,
  workspaceName,
}: RunnersOverviewScreenProps): React.ReactElement {
  const area = useRunnersArea();
  const data = useRunnersOverview(workspaceSlug);
  useDocumentHead({ title: runnersDocumentTitle(workspaceName), robots: "noindex, nofollow" });
  return (
    <>
      {platform.cliSetup === undefined ? null : <CliSetupPanel workspaceSlug={workspaceSlug} />}
      <RunnersOverview
        scope={area.scope}
        filter={data}
        pods={data.pods}
        podsLoading={data.podsLoading}
        podsFailed={data.podsFailed}
        onDelete={data.onDelete}
        onRevoke={data.onRevoke}
        onSetPaused={data.onSetPaused}
        allRunners={data.allRunners}
        userId={data.userId}
        onUpdateRunner={data.onUpdateRunner}
        action={<AddRunnerEntry />}
      />
    </>
  );
}

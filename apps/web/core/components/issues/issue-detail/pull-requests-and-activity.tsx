/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
// local imports
import { IssueGithubPullRequestsRoot } from "./github-pull-requests";
import { IssueActivity } from "./issue-activity";

type Props = {
  workspaceSlug: string;
  projectId: string;
  issueId: string;
  /** Disables the PR attach/detach controls (broader rule: non-editable / hydrating). */
  disabled?: boolean;
  /** Disables the activity/comment input (typically just archived). */
  activityDisabled?: boolean;
};

/**
 * Renders the "Pull requests" section directly above the Activity section.
 * They are composed here so every issue layout (full detail + peek variants)
 * stays in sync — render this once instead of two separate components.
 */
export const IssuePullRequestsAndActivity = observer(function IssuePullRequestsAndActivity(props: Props) {
  const { workspaceSlug, projectId, issueId, disabled = false, activityDisabled = false } = props;
  return (
    <>
      <IssueGithubPullRequestsRoot
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        issueId={issueId}
        disabled={disabled}
      />
      <IssueActivity
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        issueId={issueId}
        disabled={activityDisabled}
      />
    </>
  );
});

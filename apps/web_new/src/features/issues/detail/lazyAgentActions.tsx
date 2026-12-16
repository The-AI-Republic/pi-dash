// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Lazy entries for the issue-surface agent controls (RUN-046, RUN-048,
// NEWPIDASH-306). The rows' runners dispatch hooks ride their own chunk:
// the notification peek mounts these entries from the issues barrel, so
// a static re-export of the controls would pull the dispatch code into
// every eager barrel importer's closure, including the initial chain
// (NEWFRONT-867).
import { Button } from "@open-dash/kit";
import * as React from "react";

import type { IssueReTickActionProps, IssueRunRowProps } from "./IssueAgentActions.js";
import { ISSUE_RUN_ACTION_LABELS } from "./runAction.js";

const LazyIssueRunRow = React.lazy(() =>
  import("./IssueAgentActions.js").then((module) => ({ default: module.IssueRunRow }))
);

const LazyIssueReTickAction = React.lazy(() =>
  import("./IssueAgentActions.js").then((module) => ({ default: module.IssueReTickAction }))
);

export type IssueRunRowEntryProps = IssueRunRowProps;

/** The state-aware run row behind its own boundary; the label is known up front. */
export function IssueRunRowEntry(props: IssueRunRowEntryProps): React.ReactElement {
  return (
    <React.Suspense
      fallback={
        <Button variant="primary" size="medium" disabled data-testid="issue-run-ai">
          <span className="flex items-center gap-(--space-1)">
            <span>{ISSUE_RUN_ACTION_LABELS[props.mode]}</span>
          </span>
        </Button>
      }
    >
      <LazyIssueRunRow {...props} />
    </React.Suspense>
  );
}

export type IssueReTickActionEntryProps = IssueReTickActionProps;

/** The re-tick control behind its own boundary; mounts without suspending the host. */
export function IssueReTickActionEntry(props: IssueReTickActionEntryProps): React.ReactElement {
  return (
    <React.Suspense fallback={<p className="text-body text-(--text-muted)">Loading agent actions…</p>}>
      <LazyIssueReTickAction {...props} />
    </React.Suspense>
  );
}
